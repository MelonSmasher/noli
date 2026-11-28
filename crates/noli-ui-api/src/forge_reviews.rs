//! Review observations and exact journal actions. Provider strings are untrusted content.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeCollectionSnapshot, ForgeReadOwner, ForgeResourceHandle, ForgeUser};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewRevision {
    pub head_sha: String,
    pub base_sha: String,
    pub start_sha: Option<String>,
    pub updated_at: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubReviewEvent { Approve, RequestChanges, Comment }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReviewAction {
    Update { title: Option<String>, body: Option<String>, base_ref: Option<String> },
    SetDraft { draft: bool },
    SetReviewers { users: Vec<String> },
    Reply { thread: ForgeResourceHandle, body: String },
    SetResolved { thread: ForgeResourceHandle, resolved: bool },
    GithubReview { event: GithubReviewEvent, body: String },
    GitlabApproval { approve: bool },
    Lifecycle { change: crate::ForgeReviewLifecycleAction },
    Comment { change: crate::ForgeReviewCommentAction },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewReceipt {
    pub head_sha: String,
    /// Native review/comment ID for append operations; absent for observed state changes.
    pub native_id: Option<String>,
    pub actor_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewPermissions {
    pub update: bool,
    pub request_reviewers: bool,
    pub comment: bool,
    pub github_review: bool,
    /// None means unavailable or not confirmed on this GitLab deployment.
    pub gitlab_approve: Option<bool>,
    pub gitlab_unapprove: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewApprovals {
    /// GitHub's native review decision; absent when unavailable.
    pub review_decision: Option<String>,
    /// GitLab's native approval counts; absent when unavailable.
    pub approvals_required: Option<u32>,
    pub approvals_left: Option<u32>,
    pub approved_by: Vec<ForgeUser>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewDetail {
    pub handle: ForgeResourceHandle,
    pub title: String,
    pub body: String,
    pub base_ref: String,
    pub head_ref: String,
    pub draft: bool,
    pub open: bool,
    pub actor: ForgeUser,
    pub revision: ForgeReviewRevision,
    pub reviewers: Vec<ForgeUser>,
    pub permissions: ForgeReviewPermissions,
    pub approvals: Option<ForgeReviewApprovals>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewFile {
    pub old_path: String,
    pub new_path: String,
    pub patch: Option<String>,
    pub status: String,
    /// Binary, omitted and oversized diffs stay explicit, never empty successful patches.
    pub unavailable: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewComment {
    pub id: String,
    pub body: String,
    pub author: Option<ForgeUser>,
    pub created_at: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewThread {
    pub handle: ForgeResourceHandle,
    pub path: Option<String>,
    pub line: Option<u32>,
    pub outdated: bool,
    pub resolved: bool,
    pub can_reply: bool,
    pub can_resolve: bool,
    pub can_unresolve: bool,
    pub comments: Vec<ForgeReviewComment>,
    pub comments_truncated: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
/// Only `files` binds a revision: a diff page belongs to one head and base.
/// Threads, comments and lifecycle are read by native resource identity.
pub enum ForgeReviewRead {
    Detail { handle: ForgeResourceHandle },
    Files { handle: ForgeResourceHandle, revision: ForgeReviewRevision, page: u32 },
    Threads { handle: ForgeResourceHandle, page: u32, cursor: Option<String> },
    Discover { query: crate::ForgeReviewDiscoveryRead },
    Comments { handle: ForgeResourceHandle, read: crate::ForgeReviewCommentRead },
    Lifecycle { handle: ForgeResourceHandle },
}
impl ForgeReviewRead {
    pub fn handle(&self) -> Option<&ForgeResourceHandle> {
        match self {
            Self::Detail {handle} | Self::Files {handle,..} | Self::Threads {handle,..} | Self::Comments {handle,..} | Self::Lifecycle {handle,..} => Some(handle),
            Self::Discover {..} => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewPage<T> {
    pub items: Vec<T>,
    pub next_page: Option<u32>,
    pub next_cursor: Option<String>,
    pub truncated: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ForgeReviewData {
    Detail(ForgeReviewDetail),
    Files(ForgeReviewPage<ForgeReviewFile>),
    Threads(ForgeReviewPage<ForgeReviewThread>),
    Discovery(crate::ForgeReviewDiscoveryData),
    Comments(crate::ForgeReviewCommentData),
    Lifecycle(crate::ForgeReviewLifecycleState),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewsRequest { pub read: ForgeReviewRead, pub offline: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewsResponse {
    pub owner: ForgeReadOwner,
    pub context: ForgeCacheContext,
    pub snapshot: ForgeCollectionSnapshot<ForgeReviewData>,
}
