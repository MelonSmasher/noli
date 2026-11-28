//! The model picker consumes labels and capabilities, not provider transport details.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// First verified API premium context boundary. Managed OMP runs the model in
/// this standard-pricing window, so native auto-compaction fires before it.
/// Native prompt counts are estimates; subscription value is API-equivalent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextPricing {
    pub above_tokens: Option<u64>,
    pub source: String,
    pub fetched_ms: Option<i64>,
    pub stale: bool,
    /// feed, bundled, or unknown.
    pub provenance: String,
    /// tiered, flat, or unknown. Absence of a boundary never implies flat pricing.
    pub pricing: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Text,
    Image,
    File,
    Audio,
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelView {
    pub id: String,
    pub name: String,
    pub provider_label: String,
    pub context: u64,
    pub modalities: Vec<Modality>,
    pub reasoning_levels: Vec<String>,
    /// Concrete levels currently usable by every enabled serving candidate.
    #[serde(default)]
    pub allowed_reasoning_levels: Vec<String>,
    pub accounts: u32,
    /// Effective enablement in the requested fleet or machine policy.
    pub enabled: bool,
    pub sources: Vec<ModelSource>,
    pub stale: bool,
    /// Human availability label, including a reason when metadata is unavailable.
    #[serde(default = "ready_status")]
    pub status: String,
    #[serde(default)]
    pub context_pricing: Option<ContextPricing>,
    #[serde(default)]
    pub metadata: Option<ModelMetadata>,
    #[serde(default)]
    pub controls: Option<ModelControls>,
    #[serde(default)]
    pub strict_tools: Option<bool>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelSource {
    pub account_id: String,
    /// Provider family selector used by model rules.
    pub provider: String,
    pub label: String,
    pub enabled: bool,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub unavailable_reason: Option<String>,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub upstream_model: String,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    #[serde(default)]
    pub metadata: Option<ModelMetadata>,
    #[serde(default)]
    pub controls: Option<ModelControls>,
    #[serde(default)]
    pub strict_tools: Option<bool>,
}

fn ready_status() -> String {
    "Ready".into()
}

/// Advanced, explicit per-model limits; omitted fields keep discovery values.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct CapabilityOverrides {
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u32>,
}

/// Exact upstream advertisements; unknown and a known-empty list are distinct.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelMetadata {
    pub description: Option<String>,
    pub aliases: Option<Vec<String>>,
    pub variant_of: Option<String>,
    pub default_effort: Option<String>,
    pub max_context_window: Option<u64>,
    pub service_tiers: Option<Vec<ModelServiceTier>>,
    pub cyber_programs: Option<Vec<String>>,
    pub prefer_websockets: Option<bool>,
    pub use_responses_lite: Option<bool>,
    pub tool_mode: Option<String>,
    pub visibility: Option<String>,
    pub priority: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelServiceTier {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelControls {
    pub max_tokens: bool,
    pub temperature: bool,
    pub top_p: bool,
    pub stop: bool,
    pub service_tier: bool,
}
