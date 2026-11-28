use super::{MediaLimits, MediaStore};
use crate::canonical::{GatewayError, StreamEvent, WireProtocol};
use crate::ids::{AttemptId, RequestId};
use crate::ledger::store::GatewayStore;
use crate::provider::{ProviderError, UpstreamChunk, UpstreamResponse};
use base64::Engine;
use bytes::{Bytes, BytesMut};
use futures::{StreamExt, stream};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The image response is validated and persisted before any of its bytes commit.
/// Buffering has a hard request-wide limit, including streaming partial previews.
#[derive(Debug, Clone)]
pub struct ImageProcessor {
    media: Arc<MediaStore>,
}
impl ImageProcessor {
    pub fn new(store: Arc<GatewayStore>, limits: MediaLimits) -> Result<Self, GatewayError> {
        Ok(Self {
            media: Arc::new(MediaStore::open(store, limits)?),
        })
    }
    pub fn media(&self) -> &Arc<MediaStore> {
        &self.media
    }
    /// Expire attachments even while inference is idle. Caller owns cancellation.
    pub async fn maintenance(&self, cancel: CancellationToken) -> Result<(), GatewayError> {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tokio::select! { biased;
                _ = cancel.cancelled() => return Ok(()),
                _ = interval.tick() => {},
            }
            let media = self.media.clone();
            tokio::task::spawn_blocking(move || media.prune(crate::auth::lifecycle::now_ms()))
                .await
                .map_err(|_| GatewayError::Internal)??;
        }
    }
    pub fn wrap(
        &self,
        request: RequestId,
        attempt: AttemptId,
        protocol: WireProtocol,
        streaming: bool,
        mut response: UpstreamResponse,
        cancel: CancellationToken,
    ) -> UpstreamResponse {
        let media = self.media.clone();
        response.body = stream::once(async move {
            let mut raw = BytesMut::new();
            let mut chunks = Vec::new();
            let mut event_count = 0usize;
            loop {
                let next = tokio::select! { biased;
                    _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                    next = response.body.next() => next,
                };
                let Some(chunk) = next else {
                    break;
                };
                let chunk = chunk?;
                event_count = event_count.saturating_add(chunk.events.len());
                if chunk.raw.len() > media.limits().max_response_bytes.saturating_sub(raw.len())
                    || event_count > 65_536
                    || chunks.len() >= 65_536
                {
                    return Ok(vec![UpstreamChunk {
                        raw: Bytes::new(),
                        events: smallvec::smallvec![StreamEvent::Error(
                            GatewayError::PayloadTooLarge {
                                limit: media.limits().max_response_bytes as u64
                            }
                        )],
                    }]);
                }
                if let Some(error) = chunk
                    .events
                    .iter()
                    .find(|event| matches!(event, StreamEvent::Error(_)))
                {
                    return Ok(vec![UpstreamChunk {
                        raw: Bytes::new(),
                        events: smallvec::smallvec![error.clone()],
                    }]);
                }
                raw.extend_from_slice(&chunk.raw);
                chunks.push(chunk);
            }
            let image_events = tokio::task::spawn_blocking(move || {
                observe(&media, &request, &attempt, protocol, streaming, &raw)
            })
            .await
            .map_err(|_| ProviderError::Decode("image storage worker failed".into()))?;
            let mut image_events = match image_events {
                Ok(events) => events,
                Err(error) => {
                    return Ok(vec![UpstreamChunk {
                        raw: Bytes::new(),
                        events: smallvec::smallvec![StreamEvent::Error(error)],
                    }]);
                }
            };
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            let mut canonical_images =
                chunks
                    .iter()
                    .flat_map(|chunk| &chunk.events)
                    .filter_map(|event| match event {
                        StreamEvent::ContentBlock { index, content } if image_content(content) => {
                            Some(*index)
                        }
                        StreamEvent::ImageOutput { index, .. } => Some(*index),
                        _ => None,
                    });
            for event in &mut image_events {
                if let StreamEvent::ImageOutput { index, .. } = event
                    && let Some(canonical_index) = canonical_images.next()
                {
                    *index = canonical_index;
                }
            }
            let indices: BTreeSet<_> = image_events
                .iter()
                .filter_map(|event| match event {
                    StreamEvent::ImageOutput { index, .. } => Some(*index),
                    _ => None,
                })
                .collect();
            for chunk in &mut chunks {
                chunk.events.retain(|event| match event {
                    StreamEvent::ImageOutput { index, .. } => !indices.contains(index),
                    StreamEvent::ContentBlock { index, content } => {
                        !indices.contains(index) || !image_content(content)
                    }
                    _ => true,
                });
            }
            // Preserve native WebSocket message boundaries; concatenated JSON
            // messages are not a WebSocket frame, even when HTTP permits joining.
            let terminal_chunk = chunks
                .iter_mut()
                .find(|chunk| chunk.events.iter().any(StreamEvent::is_terminal));
            if let Some(chunk) = terminal_chunk {
                let terminal = chunk
                    .events
                    .iter()
                    .position(StreamEvent::is_terminal)
                    .unwrap_or(chunk.events.len());
                for (offset, event) in image_events.into_iter().enumerate() {
                    chunk.events.insert(terminal + offset, event);
                }
            } else if !image_events.is_empty() {
                chunks.push(UpstreamChunk {
                    raw: Bytes::new(),
                    events: image_events.into(),
                });
            }
            Ok(chunks)
        })
        .flat_map(|result| match result {
            Ok(chunks) => stream::iter(chunks).map(Ok).left_stream(),
            Err(error) => stream::once(async move { Err(error) }).right_stream(),
        })
        .boxed();
        response
    }
}
fn image_content(content: &crate::canonical::ContentPart) -> bool {
    match content {
        crate::canonical::ContentPart::Image { .. } => true,
        crate::canonical::ContentPart::ProviderNative { raw, .. } => {
            raw.parse::<Value>().is_ok_and(|value| {
                value["type"] == "image_generation_call"
                    || value["type"] == "image_url"
                    || value.get("inlineData").is_some()
                    || value.get("inline_data").is_some()
            })
        }
        _ => false,
    }
}
fn observe(
    media: &MediaStore,
    request: &RequestId,
    attempt: &AttemptId,
    protocol: WireProtocol,
    streaming: bool,
    bytes: &[u8],
) -> Result<Vec<StreamEvent>, GatewayError> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    if !streaming {
        let value = serde_json::from_slice(bytes).map_err(|_| crate::protocol::invalid())?;
        collect(&value, protocol, &mut found, &mut seen)?;
    } else {
        let text = std::str::from_utf8(bytes).map_err(|_| crate::protocol::invalid())?;
        // HTTP SSE and native WebSocket JSON are both accepted; transport output
        // remains byte-for-byte identical, including comments and whitespace.
        if text.trim_start().starts_with('{') {
            for value in serde_json::Deserializer::from_str(text).into_iter::<Value>() {
                collect(
                    &value.map_err(|_| crate::protocol::invalid())?,
                    protocol,
                    &mut found,
                    &mut seen,
                )?;
            }
        } else {
            let mut data = String::new();
            for line in text.lines().chain(std::iter::once("")) {
                let line = line.trim_end_matches('\r');
                if line.is_empty() {
                    if !data.is_empty() && data.trim() != "[DONE]" {
                        let value =
                            serde_json::from_str(&data).map_err(|_| crate::protocol::invalid())?;
                        collect(&value, protocol, &mut found, &mut seen)?;
                    }
                    data.clear();
                } else if let Some(value) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(value.strip_prefix(' ').unwrap_or(value));
                }
            }
        }
    }
    if found.len() > media.limits().max_files {
        return Err(GatewayError::PayloadTooLarge {
            limit: media.limits().max_total_bytes,
        });
    }
    let mut decoded = Vec::with_capacity(found.len());
    let mut total = 0u64;
    for (index, data, mut mime, revised) in found {
        if data.len() > media.limits().max_image_bytes.div_ceil(3).saturating_mul(4) {
            return Err(GatewayError::PayloadTooLarge {
                limit: media.limits().max_image_bytes as u64,
            });
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&data)
            .map_err(|_| crate::protocol::invalid())?;
        if mime.is_empty() {
            mime = super::media::image_mime(&bytes)
                .ok_or_else(crate::protocol::invalid)?
                .into();
        }
        if !super::media::valid_image(&bytes, &mime) {
            return Err(crate::protocol::invalid());
        }
        total = total.saturating_add(bytes.len() as u64);
        if bytes.len() > media.limits().max_image_bytes || total > media.limits().max_total_bytes {
            return Err(GatewayError::PayloadTooLarge {
                limit: media.limits().max_image_bytes as u64,
            });
        }
        decoded.push((index, bytes, mime, revised));
    }
    let now = crate::auth::lifecycle::now_ms();
    let inputs: Vec<_> = decoded
        .iter()
        .map(|(_, bytes, mime, _)| (bytes.as_slice(), mime.as_str()))
        .collect();
    let stored = media.put_many(request, attempt, &inputs, now)?;
    let mut output = Vec::with_capacity(decoded.len());
    for ((index, _, _, revised), mut stored) in decoded.into_iter().zip(stored) {
        stored.media.revised_prompt = revised;
        output.push(StreamEvent::ImageOutput {
            index,
            media: stored.media,
        });
    }
    Ok(output)
}
type FoundImage = (u32, String, String, Option<String>);
fn collect(
    value: &Value,
    protocol: WireProtocol,
    found: &mut Vec<FoundImage>,
    seen: &mut BTreeSet<String>,
) -> Result<(), GatewayError> {
    let completed = matches!(
        value["type"].as_str(),
        Some("image_generation.completed" | "image_edit.completed")
    );
    if let Some(data) = value.get("data").and_then(Value::as_array) {
        for (index, image) in data.iter().enumerate() {
            let index = if completed { found.len() } else { index };
            image_result(image, format!("data:{index}"), index as u32, found, seen)?;
        }
    }
    if let Some(images) = value.get("output").and_then(Value::as_array) {
        for (index, image) in images.iter().enumerate() {
            if image["type"] == "image_generation_call" {
                image_result(image, image_key(image, index), index as u32, found, seen)?;
            }
        }
    }
    if value["type"] == "response.output_item.done"
        && value["item"]["type"] == "image_generation_call"
    {
        let index = value["output_index"].as_u64().unwrap_or(0) as u32;
        image_result(
            &value["item"],
            image_key(&value["item"], index as usize),
            index,
            found,
            seen,
        )?;
    }
    if completed && value.get("data").is_none() {
        let index = u32::try_from(found.len()).map_err(|_| crate::protocol::invalid())?;
        image_result(value, format!("data:{index}"), index, found, seen)?;
    }
    if let Some(response) = value.get("response") {
        collect(response, protocol, found, seen)?;
    }
    if let Some(choices) = value["choices"].as_array() {
        for choice in choices {
            let content = choice
                .get("message")
                .or_else(|| choice.get("delta"))
                .unwrap_or(&Value::Null);
            if let Some(images) = content["images"].as_array() {
                for (index, image) in images.iter().enumerate() {
                    let position = image["index"].as_u64().unwrap_or(index as u64);
                    let key = format!("chat:{}:{position}", choice["index"].as_u64().unwrap_or(0));
                    image_result(image, key, index as u32, found, seen)?;
                }
            }
        }
    }
    if matches!(
        protocol,
        WireProtocol::GeminiGenerate | WireProtocol::GeminiInteractions
    ) && let Some(candidates) = value["candidates"].as_array()
    {
        for candidate in candidates {
            if let Some(parts) = candidate["content"]["parts"].as_array() {
                for part in parts {
                    if let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data"))
                    {
                        let mime = inline
                            .get("mimeType")
                            .or_else(|| inline.get("mime_type"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if mime.starts_with("image/") {
                            let data = inline["data"]
                                .as_str()
                                .ok_or_else(crate::protocol::invalid)?;
                            let index = found.len() as u32;
                            found.push((index, data.into(), mime.into(), None));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
fn image_key(value: &Value, index: usize) -> String {
    value["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("output:{index}"))
}
fn image_result(
    value: &Value,
    key: String,
    index: u32,
    found: &mut Vec<FoundImage>,
    seen: &mut BTreeSet<String>,
) -> Result<(), GatewayError> {
    let direct = value
        .get("b64_json")
        .or_else(|| value.get("result"))
        .and_then(Value::as_str);
    let url = value
        .get("url")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/image_url/url").and_then(Value::as_str));
    let format = value
        .get("output_format")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (data, mime) = if let Some(data) = direct {
        (
            data,
            match format {
                "png" => "image/png",
                "jpeg" | "jpg" => "image/jpeg",
                "webp" => "image/webp",
                "" => "",
                _ => return Err(crate::protocol::invalid()),
            },
        )
    } else if let Some(url) = url {
        let (mime, data) = url
            .strip_prefix("data:")
            .and_then(|s| s.split_once(";base64,"))
            .ok_or_else(|| crate::protocol::unsupported("", "remote image output URLs"))?;
        (data, mime)
    } else {
        return Err(crate::protocol::invalid());
    };
    if seen.insert(key) {
        found.push((
            index,
            data.into(),
            mime.into(),
            value["revised_prompt"].as_str().map(str::to_owned),
        ));
    }
    Ok(())
}

/// The dedicated Images API response retains Gemini's original usageMetadata.
pub(crate) fn gemini_response(
    mut response: UpstreamResponse,
    request: super::ImageRequest,
) -> UpstreamResponse {
    response.headers.remove(http::header::CONTENT_LENGTH);
    response.headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static(if request.stream() {
            "text/event-stream"
        } else {
            "application/json"
        }),
    );
    response.body = response.body.map(move |chunk| {
        let mut chunk = chunk?;
        if chunk.raw.is_empty() { return Ok(chunk); }
        let value: Value = serde_json::from_slice(&chunk.raw).map_err(|_| ProviderError::Decode("Gemini image response".into()))?;
        let mut data = Vec::new();
        for candidate in value["candidates"].as_array().into_iter().flatten() {
            for part in candidate["content"]["parts"].as_array().into_iter().flatten() {
                if let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data")) {
                    let mime = inline.get("mimeType").or_else(|| inline.get("mime_type")).and_then(Value::as_str).unwrap_or_default();
                    if !mime.starts_with("image/") { continue; }
                    let encoded = inline["data"].as_str().ok_or_else(|| ProviderError::Decode("Gemini image data".into()))?;
                    let format = match mime { "image/png" => "png", "image/jpeg" => "jpeg", "image/webp" => "webp", _ => return Err(ProviderError::Unsupported("image format".into())) };
                    data.push(if request.response_url() { serde_json::json!({"url":format!("data:{mime};base64,{encoded}"),"output_format":format}) }
                        else { serde_json::json!({"b64_json":encoded,"output_format":format}) });
                }
            }
        }
        if data.is_empty() { return Err(ProviderError::Decode("Gemini returned no generated image".into())); }
        let mut output = serde_json::json!({"created":crate::auth::lifecycle::now_ms()/1000,"data":data});
        if let Some(usage) = value.get("usageMetadata") { output["usageMetadata"] = usage.clone(); }
        chunk.raw = if request.stream() {
            let event = match request.operation { super::ImageOperation::Generations => "image_generation.completed", super::ImageOperation::Edits => "image_edit.completed" };
            output["type"] = event.into();
            Bytes::from(format!("event: {event}\ndata: {output}\n\n"))
        } else { serde_json::to_vec(&output).map_err(|_| ProviderError::Decode("image response encoding".into()))?.into() };
        Ok(chunk)
    }).boxed();
    response
}
