//! Protocol-independent streaming events.

use serde::{Deserialize, Serialize};

use super::content::MediaRef;
use super::error::GatewayError;
use super::reasoning::Signature;
use super::usage::UsageReport;

/// Why the model stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model finished its turn.
    EndTurn,
    /// The output token limit was reached.
    MaxTokens,
    /// A stop sequence matched.
    StopSequence,
    /// The model is waiting for tool results.
    ToolUse,
    /// Provider safety filtering ended the output.
    ContentFilter,
    /// The model refused.
    Refusal,
    /// The provider paused a long-running turn that the client may continue
    /// (Anthropic `pause_turn`).
    PauseTurn,
}

/// One event of a model response. Every stream ends with exactly one
/// terminal event: [`StreamEvent::Stop`] or [`StreamEvent::Error`].
///
/// `index` is the output block index within the response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamEvent {
    /// The response started.
    Start {
        /// Upstream response id (joins OMP `responseId` to the ledger).
        response_id: Option<String>,
        /// Model that actually answered.
        model: String,
    },
    /// Native output item identity, before the first delta or tool start.
    /// Same-protocol encoders retain it; other protocols ignore this wire ID.
    ContentBlockId {
        /// Output block index shared by the subsequent content events.
        index: u32,
        /// Protocol whose item identity this is.
        protocol: super::WireProtocol,
        /// Provider-assigned item identity, distinct from a tool call ID.
        id: String,
    },
    /// Native response metadata or transient provider progress. Anthropic
    /// metadata carries partial updates: represented values and explicit nulls
    /// can supersede earlier native-only fields. Consumers merge before filtering;
    /// foreign encoders reject remaining unrepresentable fields at completion.
    /// Other progress does not become output content.
    NativeProgress {
        protocol: super::WireProtocol,
        raw: super::RawJson,
    },
    /// Visible text.
    TextDelta {
        /// Output block index.
        index: u32,
        /// Text fragment.
        text: String,
    },
    /// Reasoning text.
    ReasoningDelta {
        /// Output block index.
        index: u32,
        /// Reasoning fragment.
        text: String,
    },
    /// The signature closing a reasoning block.
    ReasoningSignature {
        /// Output block index.
        index: u32,
        /// The signature to replay later.
        sig: Signature,
    },
    /// A tool call began.
    ToolCallStart {
        /// Output block index.
        index: u32,
        /// Call identifier.
        id: String,
        /// Tool name.
        name: String,
    },
    /// More argument JSON for an open tool call.
    ToolCallArgsDelta {
        /// Output block index.
        index: u32,
        /// Raw argument text fragment; fragments concatenate to the arguments.
        json_fragment: String,
    },
    /// The tool call's arguments are complete.
    ToolCallEnd {
        /// Output block index.
        index: u32,
    },
    /// A generated media item.
    ImageOutput {
        /// Output block index.
        index: u32,
        /// The produced media.
        media: MediaRef,
    },
    /// Complete authoritative output block. Replaces accumulated content at
    /// this index; consumers must not append duplicate text or tool output.
    /// Used for encrypted reasoning and native signed/media blocks that the
    /// incremental variants cannot represent losslessly.
    ContentBlock {
        /// Output block index, in the same namespace as delta events.
        index: u32,
        /// Complete block, including opaque replay state.
        content: super::content::ContentPart,
    },
    /// Usage counters (may repeat; the last report wins).
    Usage(UsageReport),
    /// Terminal: the model stopped normally.
    Stop(StopReason),
    /// Keeps idle connections open; carries no content.
    Keepalive,
    /// Terminal: the response failed.
    Error(GatewayError),
}

impl StreamEvent {
    /// Whether this event ends the stream.
    pub const fn is_terminal(&self) -> bool {
        matches!(self, StreamEvent::Stop(_) | StreamEvent::Error(_))
    }
}
