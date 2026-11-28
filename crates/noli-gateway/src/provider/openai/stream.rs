//! Provider-specific event policy around the shared framing/content codec.
//! Raw transport chunks remain untouched for native passthrough clients.
use super::errors;
use crate::canonical::{StreamEvent, WireProtocol, UpstreamPhase};
use crate::protocol::{StreamDecoder, StreamTransport};
use bytes::{Bytes, BytesMut};

/// Complete SSE frames are the opaque provenance commit boundary. Retain a
/// split frame until it can be decoded and its fingerprints acknowledged; a
/// failed write must not leak even a ciphertext prefix to a raw consumer.
#[derive(Default)]
pub(crate) struct Frames {
    buffer: BytesMut,
    scan: usize,
    line: usize,
}
impl Frames {
    pub fn push(&mut self, bytes: Bytes) -> Result<Vec<Bytes>, crate::provider::ProviderError> {
        if self.buffer.len().saturating_add(bytes.len()) > super::BODY_LIMIT {
            return Err(crate::provider::transport_failure(UpstreamPhase::Decode, crate::canonical::UpstreamTransportCategory::Capacity, None));
        }
        self.buffer.extend_from_slice(&bytes);
        Ok(self.frames(false))
    }
    pub fn finish(&mut self) -> Result<Vec<Bytes>, crate::provider::ProviderError> {
        let mut frames = self.frames(true);
        if self.buffer.iter().any(|byte| !byte.is_ascii_whitespace()) {
            return Err(errors::termination(UpstreamPhase::Decode));
        }
        if !self.buffer.is_empty() { frames.push(self.buffer.split().freeze()); }
        Ok(frames)
    }
    fn frames(&mut self, eof: bool) -> Vec<Bytes> {
        let mut frames = Vec::new();
        while let Some(relative) = self.buffer[self.scan..].iter().position(|byte| matches!(byte, b'\r' | b'\n')) {
            let end = self.scan + relative;
            if self.buffer[end] == b'\r' && end + 1 == self.buffer.len() && !eof {
                self.scan = end;
                return frames;
            }
            let width = if self.buffer[end] == b'\r' && self.buffer.get(end + 1) == Some(&b'\n') { 2 } else { 1 };
            let boundary = end == self.line;
            self.scan = end + width;
            self.line = self.scan;
            if boundary {
                frames.push(self.buffer.split_to(self.scan).freeze());
                self.scan = 0;
                self.line = 0;
            }
        }
        self.scan = self.buffer.len();
        frames
    }
}
pub(crate) fn frame_value(frame: &[u8]) -> Option<Value> {
    let mut data = Vec::new();
    for line in frame.split(|byte| matches!(byte, b'\r' | b'\n')) {
        if let Some(value) = line.strip_prefix(b"data:") {
            if !data.is_empty() { data.push(b'\n'); }
            data.extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
        }
    }
    serde_json::from_slice(&data).ok()
}
use serde_json::Value;

pub(crate) struct Decoder {
    decoder: StreamDecoder,
}
impl Decoder {
    pub fn new(protocol: WireProtocol, transport: StreamTransport) -> Self {
        Self {
            decoder: StreamDecoder::new(protocol, transport)
                .with_error_classifier(match transport {
                    StreamTransport::Sse => sse_error,
                    StreamTransport::WebSocket => websocket_error,
                })
                .with_ignored_response_events(noncontent_event),
        }
    }
    pub fn push(&mut self, raw: &[u8]) -> Vec<StreamEvent> {
        self.decoder.push(raw)
    }
    pub fn finish(&mut self) -> Vec<StreamEvent> {
        self.decoder.finish()
    }
}

fn sse_error(value: &Value) -> crate::canonical::GatewayError { errors::stream(value, UpstreamPhase::SseStream) }
fn websocket_error(value: &Value) -> crate::canonical::GatewayError { errors::stream(value, UpstreamPhase::WebsocketStream) }

fn noncontent_event(value: &Value) -> bool {
    let Some(kind) = value["type"].as_str() else {
        return false;
    };
    // Forward-compatible sideband events have no canonical content. Do not use
    // an unconditional unknown-event fallback: a new content delta, output item,
    // or terminal event still needs a codec and must not silently lose semantics.
    !kind.is_empty()
        && ![
            ".delta",
            ".added",
            ".done",
            ".completed",
            ".failed",
            ".incomplete",
            ".cancelled",
        ]
        .iter()
        .any(|suffix| kind.ends_with(suffix))
        && ![
            "response",
            "item",
            "part",
            "delta",
            "text",
            "arguments",
            "content",
            "output",
            "input",
            "encrypted_content",
            "output_index",
            "content_index",
            "item_id",
        ]
        .iter()
        .any(|field| value.get(field).is_some())
}
