//! Current local policy and authenticated measurements for Noli Auto.
//! Task cost is USD micros per measured benchmark task, not token pricing or a subscription charge.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Freshness belongs to the observed snapshot, not the time a client opens this view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BenchmarkDataStatus {
    pub source: String,
    pub snapshot_id: Option<String>,
    /// SHA-256 of the exact authenticated publisher bytes.
    pub digest: Option<String>,
    /// bundled, cache, network, or unavailable.
    pub origin: String,
    pub checked_ms: Option<i64>,
    /// Unknown when the publisher does not authenticate a publication timestamp.
    pub published_ms: Option<i64>,
    pub stale: bool,
    pub status: String,
}

/// Every nondominated point remains visible. Only the Judge request is bounded.
/// Above `limit`, sort by cost ascending, intelligence descending, model/effort/record ID,
/// and select indices floor(i * (total - 1) / (limit - 1)), including both extremes.
/// `judge_candidate` identifies that deterministic, cost-rank coverage representation;
/// omitted points are still frontier points, never dominated or silently discarded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FrontierRepresentation {
    pub total: u32,
    pub shown_to_judge: u32,
    pub limit: u32,
    /// complete or evenly_spaced_cost_rank_including_extremes.
    pub strategy: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelComparisonPair {
    pub model: String,
    pub name: String,
    /// Exact measured Low/Medium/High/Xhigh, or explicit Off for nonreasoning models.
    pub effort: String,
    pub record_id: String,
    pub intelligence_milli: u32,
    pub cost_per_task_micros: u64,
    pub estimated: bool,
    pub frontier: bool,
    pub judge_candidate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelComparisonExclusion {
    /// Local transport model ID when matched; original publisher record ID otherwise.
    pub model: String,
    pub effort: Option<String>,
    pub reason: String,
}

/// Preview without a prompt. First submit repeats the same computation with actual
/// prompt bytes, image reserves, and an immutable local policy/catalog/data boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelComparison {
    pub policy_revision: u64,
    pub data: BenchmarkDataStatus,
    pub pairs: Vec<ModelComparisonPair>,
    pub exclusions: Vec<ModelComparisonExclusion>,
    /// Effective available local Main/Judge, including existing role inheritance.
    pub main_model: Option<String>,
    pub judge_model: Option<String>,
    pub main_name: Option<String>,
    pub judge_name: Option<String>,
    pub judge_inherits_main: bool,
    pub enabled: bool,
    pub frontier: FrontierRepresentation,
    pub context_reserve_tokens: u64,
    pub task_context_note: String,
}
