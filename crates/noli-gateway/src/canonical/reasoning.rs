//! Reasoning configuration and opaque reasoning state.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::ids::AccountId;
use crate::provider::ProviderFamily;

/// Reasoning effort level, the union of the levels managed OMP emits
/// (`none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    /// Reasoning disabled.
    None,
    /// Smallest non-zero effort.
    Minimal,
    /// Low effort.
    Low,
    /// Medium effort.
    Medium,
    /// High effort.
    High,
    /// Extra-high effort.
    Xhigh,
    /// Maximum effort.
    Max,
}

impl Effort {
    /// Every level, lowest first.
    pub const ALL: [Effort; 7] = [
        Effort::None,
        Effort::Minimal,
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::Xhigh,
        Effort::Max,
    ];

    /// The wire spelling (`xhigh`, …), identical to the serde form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Effort::None => "none",
            Effort::Minimal => "minimal",
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        }
    }
}

impl fmt::Display for Effort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An effort string that is not one of [`Effort::ALL`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown reasoning effort `{0}`")]
pub struct UnknownEffort(pub String);

impl FromStr for Effort {
    type Err = UnknownEffort;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Effort::ALL
            .into_iter()
            .find(|effort| effort.as_str() == value)
            .ok_or_else(|| UnknownEffort(value.to_owned()))
    }
}

/// How much reasoning summary the client asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSummary {
    /// Provider chooses.
    Auto,
    /// Short summary.
    Concise,
    /// Long summary.
    Detailed,
}

/// Requested reasoning behavior.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReasoningConfig {
    /// Effort level (OpenAI-style, Anthropic adaptive effort).
    pub effort: Option<Effort>,
    /// Explicit thinking-token budget (Anthropic/Gemini style).
    pub budget_tokens: Option<u32>,
    /// Requested summary detail.
    pub summary: Option<ReasoningSummary>,
    /// Whether encrypted reasoning state must be returned for replay.
    pub include_encrypted: bool,
}

/// The upstream that produced a piece of opaque reasoning.
///
/// Opaque reasoning only replays into the same family, account and upstream
/// model; anything else is a capability error naming the item (#86).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReasoningOrigin {
    /// Provider family that signed or encrypted the reasoning.
    pub family: ProviderFamily,
    /// Account the reasoning was produced under.
    pub account: AccountId,
    /// Model name as sent upstream.
    pub upstream_model: String,
}

/// A reasoning signature that must be replayed unchanged (Anthropic
/// `thinking.signature`, Gemini thought signatures).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    /// The signature exactly as the provider returned it.
    pub value: String,
    /// Who produced it; `None` when it arrived from a client without a
    /// Gateway origin (it then only replays to the account in use).
    pub origin: Option<ReasoningOrigin>,
}

/// Encrypted reasoning state (OpenAI Responses `encrypted_content`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedReasoning {
    /// The provider's reasoning item id, when it has one.
    pub item_id: Option<String>,
    /// The opaque encrypted payload exactly as returned.
    pub data: String,
    /// Who produced it; see [`Signature::origin`].
    pub origin: Option<ReasoningOrigin>,
}
