//! Message content parts, media references and verbatim JSON.

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use url::Url;

use super::WireProtocol;
use super::reasoning::{EncryptedReasoning, Signature};

/// A JSON value kept as the exact text it arrived as.
///
/// Tool arguments, tool schemas and provider-native items are carried through
/// translation without re-encoding, so key order, number spelling and
/// whitespace survive byte-for-byte.
#[derive(Clone)]
pub struct RawJson(Box<RawValue>);

impl RawJson {
    /// Validates `json` as a single JSON value and keeps its text unchanged.
    pub fn from_string(json: String) -> Result<Self, serde_json::Error> {
        RawValue::from_string(json).map(Self)
    }

    /// Encodes `value` as compact JSON.
    pub fn from_value<T: Serialize + ?Sized>(value: &T) -> Result<Self, serde_json::Error> {
        serde_json::value::to_raw_value(value).map(Self)
    }

    /// The exact JSON text.
    pub fn get(&self) -> &str {
        self.0.get()
    }

    /// Decodes the JSON text into `T`.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_str(self.get())
    }
}

impl PartialEq for RawJson {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl Eq for RawJson {}

impl fmt::Debug for RawJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RawJson").field(&self.get()).finish()
    }
}

impl fmt::Display for RawJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.get())
    }
}

impl Serialize for RawJson {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RawJson {
    /// Requires a serde_json text deserializer reached without buffering:
    /// containers of `RawJson` must not use `#[serde(flatten)]` or internally
    /// tagged / untagged enums.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Box::<RawValue>::deserialize(deserializer).map(Self)
    }
}

/// Where media bytes come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MediaSource {
    /// Base64 data carried in the request.
    Inline {
        /// IANA media type, e.g. `image/png`.
        media_type: String,
        /// Standard base64 without a `data:` prefix.
        data: String,
    },
    /// A URL the upstream fetches itself.
    Url {
        /// The media location.
        url: Url,
    },
    /// A file already uploaded to the upstream provider.
    ProviderFile {
        /// The provider's file identifier.
        file_id: String,
    },
    /// A file stored by the Gateway under `<data>/gateway/media/`.
    Stored {
        /// Gateway media identifier (a file name inside the media directory).
        media_id: String,
        /// IANA media type.
        media_type: String,
    },
}

/// Media produced by a model (for example a generated image).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaRef {
    /// Where the produced bytes are.
    pub source: MediaSource,
    /// The prompt the provider actually used, when it rewrote the request.
    pub revised_prompt: Option<String>,
}

/// Requested image fidelity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageDetail {
    /// Provider default.
    Auto,
    /// Reduced resolution.
    Low,
    /// Full resolution.
    High,
}

/// Prompt-cache lifetime requested for a cache breakpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheTtl {
    /// No TTL was specified on the provider's cache marker. Preserve omission
    /// when emitting it; this is not an explicit five-minute request.
    ProviderDefault,
    /// The provider's short cache (Anthropic 5 minutes).
    FiveMinutes,
    /// The extended cache (Anthropic 1 hour).
    OneHour,
}

/// An explicit cache breakpoint on a content part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheControl {
    /// Requested lifetime of the cached prefix.
    pub ttl: CacheTtl,
}

/// One piece of message content.
///
/// Externally tagged on purpose: internally tagged enums buffer their fields,
/// which cannot carry [`RawJson`]. The same rule applies to every type that
/// (transitively) contains `RawJson`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentPart {
    /// Plain text.
    Text {
        /// The text.
        text: String,
        /// Cache breakpoint ending at this part.
        cache: Option<CacheControl>,
    },
    /// An image input.
    Image {
        /// Image bytes or location.
        source: MediaSource,
        /// Requested fidelity.
        detail: Option<ImageDetail>,
    },
    /// A document input.
    File {
        /// File bytes or location.
        source: MediaSource,
        /// IANA media type when known separately from the source.
        mime: Option<String>,
        /// Original file name.
        name: Option<String>,
    },
    /// An audio input.
    Audio {
        /// Audio bytes or location.
        source: MediaSource,
        /// Container/codec name as the client sent it (`wav`, `mp3`, …).
        format: String,
    },
    /// A tool call made by the assistant.
    ToolCall {
        /// Call identifier, unique within the conversation.
        id: String,
        /// Tool name.
        name: String,
        /// Arguments exactly as the model produced them.
        arguments: RawJson,
    },
    /// The result of a tool call.
    ToolResult {
        /// The [`ContentPart::ToolCall`] id this answers.
        call_id: String,
        /// Result content.
        content: Vec<ContentPart>,
        /// Whether the tool reported failure.
        is_error: bool,
    },
    /// Model reasoning, possibly opaque.
    Reasoning {
        /// Readable reasoning or summary text.
        text: Option<String>,
        /// Signature that must be replayed with the text (Anthropic).
        signature: Option<Signature>,
        /// Encrypted reasoning state (OpenAI Responses).
        encrypted: Option<EncryptedReasoning>,
        /// Whether the provider redacted this reasoning block.
        redacted: bool,
    },
    /// A model refusal.
    Refusal {
        /// Refusal text.
        text: String,
    },
    /// A protocol item with no canonical equivalent, preserved verbatim and
    /// only re-emitted to the same protocol.
    ProviderNative {
        /// Protocol the item belongs to.
        protocol: WireProtocol,
        /// The item exactly as received.
        raw: RawJson,
    },
}
