use super::{errors, interactions, transport};
use crate::canonical::{
    GatewayError, StopReason, StreamEvent, UsageReport, WireProtocol,
};
use crate::protocol::{StreamDecoder, StreamTransport};
use crate::provider::{ProviderError, UpstreamChunk, UpstreamResponse};
use bytes::Bytes;
use futures::{StreamExt, stream};
use tokio_util::sync::CancellationToken;

struct Framer {
    pending: Vec<u8>,
    data: Vec<u8>,
}
impl Framer {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, ProviderError> {
        if self.pending.len() + self.data.len() + bytes.len() > 32 * 1024 * 1024 {
            return Err(errors::decode());
        }
        self.pending.extend_from_slice(bytes);
        let mut frames = Vec::new();
        let mut consumed = 0;
        while let Some(end) = self.pending[consumed..]
            .iter()
            .position(|b| matches!(b, b'\r' | b'\n'))
        {
            let end = consumed + end;
            if self.pending[end] == b'\r' && end + 1 == self.pending.len() {
                break;
            }
            let line = &self.pending[consumed..end];
            consumed = end
                + 1
                + usize::from(
                    self.pending[end] == b'\r' && self.pending.get(end + 1) == Some(&b'\n'),
                );
            if line.is_empty() {
                if !self.data.is_empty() {
                    self.data.pop();
                    frames.push(std::mem::take(&mut self.data));
                }
            } else if let Some(data) = line.strip_prefix(b"data:") {
                self.data
                    .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                self.data.push(b'\n');
            }
        }
        self.pending.drain(..consumed);
        Ok(frames)
    }
}
pub(super) async fn response(
    response: reqwest::Response,
    protocol: WireProtocol,
    streaming: bool,
    native: bool,
    cancel: CancellationToken,
    deadline: impl Into<crate::provider::Deadline>,
) -> Result<UpstreamResponse, ProviderError> {
    let deadline = deadline.into();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    if !(200..300).contains(&status) {
        let bytes = transport::collect(response, &cancel, deadline, 64 * 1024).await?;
        return Err(errors::upstream(status, &headers, &bytes));
    }
    if !streaming {
        let raw = transport::collect(response, &cancel, deadline, 32 * 1024 * 1024).await?;
        let value: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|_| errors::decode())?;
        let events = if value.get("error").is_some() {
            vec![StreamEvent::Error(errors::in_band(&value))]
        } else if protocol == WireProtocol::GeminiInteractions {
            interactions::complete(&value, true).map_err(errors::translation)?
        } else if native {
            // Native output is forwarded from raw, not reconstructed through the
            // single-candidate canonical codec. Observe only identity, usage and
            // terminal status; promptFeedback and every candidate stay verbatim.
            let stop = if value["promptFeedback"].get("blockReason").is_some() {
                StopReason::ContentFilter
            } else {
                value["candidates"]
                    .as_array()
                    .filter(|c| c.len() == 1)
                    .and_then(|c| c[0]["finishReason"].as_str())
                    .and_then(|s| crate::protocol::response::stop(s).ok())
                    .unwrap_or(StopReason::EndTurn)
            };
            vec![
                StreamEvent::Start {
                    response_id: value["responseId"].as_str().map(str::to_owned),
                    model: value["modelVersion"].as_str().unwrap_or_default().into(),
                },
                StreamEvent::Usage(crate::protocol::response::usage(
                    protocol,
                    &value["usageMetadata"],
                    UsageReport::default(),
                )),
                StreamEvent::Stop(stop),
            ]
        } else {
            let parsed =
                crate::protocol::parse_response(protocol, &raw).map_err(errors::translation)?;
            let mut events = vec![StreamEvent::Start {
                response_id: parsed.response_id,
                model: parsed.model,
            }];
            for (index, content) in parsed.content.into_iter().enumerate() {
                events.push(StreamEvent::ContentBlock {
                    index: index as u32,
                    content,
                });
            }
            events.push(StreamEvent::Usage(parsed.usage));
            events.push(StreamEvent::Stop(parsed.stop));
            events
        };
        return Ok(UpstreamResponse {
            status,
            headers,
            body: stream::once(async move {
                Ok(UpstreamChunk {
                    raw,
                    events: events.into(),
                })
            })
            .boxed(),
        });
    }
    struct State {
        wire: futures::stream::BoxStream<'static, Result<Bytes, reqwest::Error>>,
        decoder: StreamDecoder,
        interactions: interactions::Decoder,
        framer: Framer,
        cancel: CancellationToken,
        deadline: crate::provider::Deadline,
        ended: bool,
        protocol: WireProtocol,
    }
    let state = State {
        wire: response.bytes_stream().boxed(),
        decoder: StreamDecoder::new(protocol, StreamTransport::Sse)
            .with_error_classifier(errors::in_band),
        interactions: interactions::Decoder::default(),
        framer: Framer {
            pending: Vec::new(),
            data: Vec::new(),
        },
        cancel,
        deadline,
        ended: false,
        protocol,
    };
    let body = stream::unfold(state, |mut state| async move {
        if state.ended {
            return None;
        }
        let next = transport::guarded(&state.cancel, state.deadline, state.wire.next()).await;
        let result = match next {
            Err(error) => {
                state.ended = true;
                Err(error)
            }
            Ok(Some(Err(error))) => {
                state.ended = true;
                Err(errors::transport(error))
            }
            Ok(None) => {
                state.ended = true;
                let events = if state.protocol == WireProtocol::GeminiInteractions {
                    state.interactions.finish()
                } else {
                    state.decoder.finish()
                };
                Ok(UpstreamChunk {
                    raw: Bytes::new(),
                    events: events.into(),
                })
            }
            Ok(Some(Ok(bytes))) => {
                let mut events = Vec::new();
                if state.protocol == WireProtocol::GeminiInteractions {
                    match state.framer.push(&bytes) {
                        Err(e) => {
                            state.ended = true;
                            return Some((Err(e), state));
                        }
                        Ok(frames) => {
                            for frame in frames {
                                if frame == b"[DONE]" {
                                    continue;
                                }
                                match serde_json::from_slice(&frame)
                                    .map_err(|_| GatewayError::Interrupted)
                                    .and_then(|value| state.interactions.event(&value))
                                {
                                    Ok(next) => events.extend(next),
                                    Err(error) => events.push(StreamEvent::Error(error)),
                                }
                                if events.last().is_some_and(StreamEvent::is_terminal) {
                                    break;
                                }
                            }
                        }
                    }
                } else {
                    events = state.decoder.push(&bytes);
                }
                state.ended = events
                    .iter()
                    .any(|e| matches!(e, StreamEvent::Error(_) | StreamEvent::Stop(_)));
                Ok(UpstreamChunk {
                    raw: bytes,
                    events: events.into(),
                })
            }
        };
        Some((result, state))
    })
    .boxed();
    Ok(UpstreamResponse {
        status,
        headers,
        body,
    })
}
