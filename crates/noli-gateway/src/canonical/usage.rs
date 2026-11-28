//! Token and call counts reported for one upstream attempt.

use serde::{Deserialize, Serialize};

/// One counter together with how trustworthy it is.
///
/// Missing usage is [`Count::Unknown`], never zero.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(
    tag = "quality",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Count {
    /// The provider reported this value.
    Reported(u64),
    /// The Gateway estimated this value (for example by tokenizing).
    Estimated(u64),
    /// No value is available.
    #[default]
    Unknown,
}

impl Count {
    /// The value, whether reported or estimated.
    pub const fn value(self) -> Option<u64> {
        match self {
            Count::Reported(value) | Count::Estimated(value) => Some(value),
            Count::Unknown => None,
        }
    }
}

/// Usage for one attempt, split into the buckets pricing needs.
///
/// Field semantics are normalized per provider by #92: `input` excludes
/// cached input, `reasoning` is a subset of `output`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct UsageReport {
    /// Uncached input tokens.
    pub input: Count,
    /// Output tokens, including reasoning.
    pub output: Count,
    /// Input tokens served from the prompt cache.
    pub cache_read: Count,
    /// Total input tokens written to cache, independent of the TTL breakdown.
    /// Never add this total to the 5-minute and 1-hour components.
    #[serde(default)]
    pub cache_write: Count,
    /// Input tokens written to the 5-minute cache.
    pub cache_write_5m: Count,
    /// Input tokens written to the 1-hour cache.
    pub cache_write_1h: Count,
    /// Reasoning tokens (a subset of `output`).
    pub reasoning: Count,
    /// Generated images.
    pub images: Count,
    /// Provider-hosted web search calls.
    pub web_search_calls: Count,
}
