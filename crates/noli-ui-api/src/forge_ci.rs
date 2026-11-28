//! Native CI observations. Run attempts and external checks have distinct identities.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeFreshness, ForgeRepositoryRef, ForgeResourceHandle, ChecksState};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiSelection {
    pub sha: Option<String>,
    pub git_ref: Option<String>,
    pub review: Option<ForgeResourceHandle>,
    pub run: Option<ForgeResourceHandle>,
    pub attempt: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiRequest {
    pub selection: ForgeCiSelection,
    pub include_retried: bool,
    pub offline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiResponse {
    pub context: ForgeCacheContext,
    pub observation: ForgeCiObservation,
    pub freshness: ForgeFreshness,
    pub fetched_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiObservation {
    pub selection: ForgeCiSelection,
    /// Review head and merged-result pipeline commit are not interchangeable.
    pub review_head_sha: Option<String>,
    pub runs: Vec<ForgeCiRun>,
    pub selected_run: Option<ForgeCiRun>,
    /// GitLab merge-request head pipeline, when the native review reports one.
    pub current_run: Option<ForgeResourceHandle>,
    pub jobs: Vec<ForgeCiJob>,
    pub bridges: Vec<ForgeCiBridge>,
    pub suites: Vec<ForgeCiSuite>,
    pub checks: Vec<ForgeCiCheck>,
    pub requirements: ForgeCiRequirements,
    pub complete: bool,
    pub limitations: Vec<String>,
    pub summary: Option<ChecksState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiRun {
    pub handle: ForgeResourceHandle,
    pub name: String,
    pub sha: String,
    pub git_ref: String,
    pub event: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub attempt: Option<u32>,
    /// Observed by a separate current-run read, never inferred from a selected attempt.
    pub latest_attempt: Option<u32>,
    pub suite_id: Option<String>,
    pub created_ms: Option<i64>,
    pub updated_ms: Option<i64>,
    pub referenced_workflows: Vec<ForgeCiWorkflowReference>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiWorkflowReference {
    pub path: String,
    pub sha: String,
    pub git_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiJob {
    pub handle: ForgeResourceHandle,
    pub run: ForgeResourceHandle,
    pub name: String,
    pub stage: Option<String>,
    pub status: String,
    pub conclusion: Option<String>,
    pub attempt: Option<u32>,
    pub allow_failure: bool,
    pub retried: bool,
    pub failure_reason: Option<String>,
    pub steps: Vec<ForgeCiStep>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiStep {
    pub number: u32,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiBridge {
    pub job: ForgeCiJob,
    /// Reference only. Opening it requires its own repository authorization.
    pub downstream: Option<ForgeCiDownstream>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiDownstream {
    pub id: String,
    /// Some deployments omit project_id. A web URL never fills that gap.
    pub repository: Option<ForgeRepositoryRef>,
    pub handle: Option<ForgeResourceHandle>,
    pub sha: String,
    pub git_ref: String,
    pub status: String,
    pub web_url: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiSuite {
    pub id: String,
    pub app_id: Option<String>,
    pub app_name: Option<String>,
    pub sha: String,
    pub status: String,
    pub conclusion: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeCiCheckKind { CheckRun, CommitStatus, ExternalStatus }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiCheck {
    pub id: String,
    pub name: String,
    pub kind: ForgeCiCheckKind,
    pub app_id: Option<String>,
    pub suite_id: Option<String>,
    pub sha: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub required: Option<bool>,
    /// None means the provider has not identified whether this is a CI job.
    pub ci_job: Option<bool>,
    pub web_url: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiRequirement {
    pub name: String,
    pub app_id: Option<String>,
    pub kind: Option<ForgeCiCheckKind>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiRequirements {
    /// False includes denied, unsupported, unknown and truncated rule evidence.
    pub complete: bool,
    pub checks: Vec<ForgeCiRequirement>,
    pub pipeline_required: Option<bool>,
}
