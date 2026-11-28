//! Bounded review discovery in the selected repository and acting account.
use crate::{ForgeResourceHandle, ForgeReviewPage, ForgeUser, StableRepositoryId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const FORGE_REVIEW_DISCOVERY_PAGE_SIZE: u32 = 50;
pub const FORGE_REVIEW_DISCOVERY_MAX_PAGES: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReviewDiscoveryState { Open, Closed, Merged, All }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReviewStatusScope {
    Authored,
    Assigned,
    /// GitHub's pending direct review requests; GitLab's native reviewer assignment scope.
    ReviewRequested,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReviewDiscoveryRead {
    List { state: ForgeReviewDiscoveryState, page: u32, cursor: Option<String> },
    Status { scope: ForgeReviewStatusScope, state: ForgeReviewDiscoveryState, page: u32, cursor: Option<String> },
    /// Both the branch name and its source repository must match exactly.
    SourceBranch { source_repository: StableRepositoryId, branch: String, state: ForgeReviewDiscoveryState, page: u32, cursor: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewSummary {
    pub handle: ForgeResourceHandle,
    pub title: String,
    pub state: ForgeReviewDiscoveryState,
    pub draft: bool,
    pub author: Option<ForgeUser>,
    /// None means the source repository was deleted or is not visible.
    pub source_repository: Option<StableRepositoryId>,
    pub source_branch: String,
    pub target_branch: String,
    pub head_sha: Option<String>,
    pub updated_ms: i64,
    /// Native GitHub statusCheckRollup state or GitLab pipeline status. None is unknown.
    pub ci_state: Option<String>,
    /// Native GitHub reviewDecision or GitLab detailed_merge_status. None is unknown.
    pub review_state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ForgeReviewDiscoveryData {
    List(ForgeReviewPage<ForgeReviewSummary>),
    Status { scope: ForgeReviewStatusScope, actor: ForgeUser, page: ForgeReviewPage<ForgeReviewSummary> },
    SourceBranch(ForgeReviewPage<ForgeReviewSummary>),
}
