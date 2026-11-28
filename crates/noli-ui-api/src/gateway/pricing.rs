//! Price cards use explicit units; absent rates remain unknown.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// USD per million tokens, except image and web-search rates (USD per unit).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RatesInput {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    /// Provider default for aggregate writes with no known TTL split.
    pub cache_write: Option<f64>,
    pub cache_write_5m: Option<f64>,
    pub cache_write_1h: Option<f64>,
    pub reasoning: Option<f64>,
    pub image: Option<f64>,
    pub web_search: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PriceView {
    pub model: String,
    pub model_label: String,
    pub rates: RatesInput,
    pub effective_from_ms: i64,
    pub source_label: String,
    pub overridden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PricingStatus {
    pub updated_ms: Option<i64>,
    pub refreshing: bool,
    pub stale: bool,
    pub models: u32,
    pub message: Option<String>,
}
