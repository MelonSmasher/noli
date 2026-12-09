//! The protocol-independent request/response model every client protocol
//! translates into and every provider adapter translates out of.
//!
//! Types are defined here (GW-00); parse/emit and translation logic live in
//! `protocol/` and `translate/` (#84).
//!
//! Serde rule: any type that (transitively) contains [`RawJson`] uses
//! externally tagged enums and no `#[serde(flatten)]`, so raw JSON text is
//! never buffered through `serde_json::Value`.

pub mod content;
pub mod diagnostic;
pub mod error;
pub mod message;
pub mod reasoning;
pub mod stream;
pub mod tool;
pub mod usage;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use content::{
    CacheControl, CacheTtl, ContentPart, ImageDetail, MediaRef, MediaSource, RawJson,
};
pub use error::{AccountBlock, AccountBlockCause, ErrorClass, GatewayError, PoolExhaustionReason, QuotaScope, TimeoutPhase};
pub use diagnostic::{BlockPath, ContextTokens, ProviderRequestId, UpstreamDiagnostic, UpstreamErrorCode, UpstreamErrorDetail, UpstreamEvent, UpstreamPhase, UpstreamStatusSource, UpstreamTransportCategory};
pub use message::{Message, Role};
pub use reasoning::{
    Effort, EncryptedReasoning, ReasoningConfig, ReasoningOrigin, ReasoningSummary, Signature,
    UnknownEffort,
};
pub use stream::{StopReason, StreamEvent};
pub use tool::{ToolChoice, ToolDef};
pub use usage::{Count, UsageReport};

/// A client- or upstream-facing wire protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireProtocol {
    /// OpenAI `/v1/chat/completions`.
    OpenAiChat,
    /// OpenAI `/v1/responses` (HTTP and WebSocket).
    OpenAiResponses,
    /// Anthropic `/v1/messages`.
    AnthropicMessages,
    /// Gemini `generateContent` / `streamGenerateContent`.
    GeminiGenerate,
    /// Gemini `interactions`.
    GeminiInteractions,
    /// The ChatGPT/Codex backend Responses dialect.
    CodexResponses,
}

/// Generation limits and sampling.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OutputConfig {
    /// Maximum output tokens.
    pub max_tokens: Option<u32>,
    /// Stop sequences.
    pub stop: Vec<String>,
    /// Sampling temperature.
    pub temperature: Option<f64>,
    /// Nucleus sampling.
    pub top_p: Option<f64>,
    /// Required output shape.
    pub response_format: Option<ResponseFormat>,
    /// Provider service tier exactly as requested (`auto`, `flex`,
    /// `priority`, …); kept as text so new tiers are never dropped.
    pub service_tier: Option<String>,
}

/// Required output shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseFormat {
    /// Free text.
    Text,
    /// Any JSON object.
    JsonObject,
    /// JSON matching a schema.
    JsonSchema {
        /// Schema name.
        name: String,
        /// The JSON Schema, verbatim.
        schema: RawJson,
        /// Strict adherence.
        strict: Option<bool>,
    },
}

/// How long the provider should keep a prompt cache entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheRetention {
    /// The provider's default in-memory retention.
    InMemory,
    /// Extended 24-hour retention (OpenAI `24h`).
    #[serde(rename = "24h")]
    Extended24h,
}

/// Request-level prompt-cache hints.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CacheHints {
    /// OpenAI `prompt_cache_key`; also an affinity hint.
    pub prompt_cache_key: Option<String>,
    /// Requested retention.
    pub retention: Option<CacheRetention>,
}

/// Unknown top-level fields of one protocol, kept verbatim by field name.
pub type ExtensionBag = BTreeMap<String, RawJson>;

/// Protocol-specific request fields that have no canonical meaning.
///
/// They are never dropped: translation re-emits a bag only to its own
/// protocol and otherwise rejects or ignores it according to the #84 matrix.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProviderExtensions(BTreeMap<WireProtocol, ExtensionBag>);

impl ProviderExtensions {
    /// The bag for `protocol`, if any field was kept.
    pub fn get(&self, protocol: WireProtocol) -> Option<&ExtensionBag> {
        self.0.get(&protocol)
    }

    /// The bag for `protocol`, created on first use.
    pub fn bag_mut(&mut self, protocol: WireProtocol) -> &mut ExtensionBag {
        self.0.entry(protocol).or_default()
    }

    /// Removes and returns the bag for `protocol`.
    pub fn take(&mut self, protocol: WireProtocol) -> Option<ExtensionBag> {
        self.0.remove(&protocol)
    }

    /// Protocols that have kept fields.
    pub fn protocols(&self) -> impl Iterator<Item = WireProtocol> + '_ {
        self.0.keys().copied()
    }

    /// Whether no protocol kept any field.
    pub fn is_empty(&self) -> bool {
        self.0.values().all(BTreeMap::is_empty)
    }
}

/// One model request in canonical form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalRequest {
    /// Model name as the client requested it (before alias resolution).
    pub model: String,
    /// System instructions.
    pub system: Vec<ContentPart>,
    /// Conversation turns, oldest first.
    pub messages: Vec<Message>,
    /// Declared tools.
    pub tools: Vec<ToolDef>,
    /// Tool-use constraint.
    pub tool_choice: Option<ToolChoice>,
    /// Whether several tool calls may be issued at once.
    pub parallel_tool_calls: Option<bool>,
    /// Reasoning request.
    pub reasoning: Option<ReasoningConfig>,
    /// Output limits and sampling.
    pub output: OutputConfig,
    /// Prompt-cache hints.
    pub cache: CacheHints,
    /// Whether the client wants a stream.
    pub stream: bool,
    /// Client metadata (OpenAI `metadata`, Anthropic `metadata`).
    pub metadata: BTreeMap<String, serde_json::Value>,
    /// Protocol-specific fields with no canonical meaning.
    pub extensions: ProviderExtensions,
}

/// What a request needs from the model and account that serve it; computed
/// before dispatch so capability errors never reach an upstream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CapabilityNeeds {
    /// Function tools are declared.
    pub tools: bool,
    /// Parallel tool calls are allowed and tools are declared.
    pub parallel_tools: bool,
    /// Reasoning is requested.
    pub reasoning: bool,
    /// Opaque reasoning from this origin is replayed and must go back to
    /// the same family, account and upstream model.
    pub reasoning_replay: Option<ReasoningOrigin>,
    /// Image inputs are present.
    pub image_in: bool,
    /// File inputs are present.
    pub file_in: bool,
    /// Audio inputs are present.
    pub audio_in: bool,
    /// Image output is requested.
    pub image_out: bool,
    /// A JSON schema / JSON object output is requested.
    pub structured_output: bool,
    /// Explicit prompt caching is requested.
    pub prompt_cache: bool,
    /// Lower bound on the context window, in tokens.
    pub min_context: u64,
}
