//! Provider-native comment positions and owned draft observations.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeReviewPage, ForgeUser, GithubReviewEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReviewCommentSide { Left, Right }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReviewCommentPosition {
    Github { commit_id: String, path: String, side: ForgeReviewCommentSide, line: u32, start_line: Option<u32>, start_side: Option<ForgeReviewCommentSide> },
    Gitlab { base_sha: String, start_sha: String, head_sha: String, old_path: String, new_path: String, old_line: Option<u32>, new_line: Option<u32> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReviewCommentKind { TopLevel, Inline, DraftReview, DraftNote }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewCommentRef {
    pub kind: ForgeReviewCommentKind,
    pub id: String,
    /// Required for GitHub pending review notes. Never inferred from another review.
    pub review_id: Option<String>,
    pub expected_body: String,
    pub expected_updated_at: Option<String>,
    pub expected_position: Option<ForgeReviewCommentPosition>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReviewCommentAction {
    Create { body: String, position: Option<ForgeReviewCommentPosition> },
    Edit { comment: ForgeReviewCommentRef, body: String },
    Delete { comment: ForgeReviewCommentRef },
    /// GitHub pending reviews. GitLab drafts are individual native draft notes.
    CreateDraftReview { body: String },
    EditDraftReview { review: ForgeReviewCommentRef, body: String },
    DeleteDraftReview { review: ForgeReviewCommentRef },
    PublishDraftReview { review: ForgeReviewCommentRef, event: GithubReviewEvent, body: String },
    CreateDraftNote { review: Option<ForgeReviewCommentRef>, body: String, position: Option<ForgeReviewCommentPosition> },
    EditDraftNote { note: ForgeReviewCommentRef, body: String },
    DeleteDraftNote { note: ForgeReviewCommentRef },
    /// GitLab publishes a single native draft note.
    PublishDraftNote { note: ForgeReviewCommentRef },
    /// GitLab bulk publish requires the exact observed set, not a wildcard.
    PublishDrafts { notes: Vec<ForgeReviewCommentRef> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "collection", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReviewCommentRead {
    Published { kind: ForgeReviewCommentKind, page: u32 },
    DraftReviews { page: u32 },
    DraftNotes { review: Option<ForgeReviewCommentRef>, page: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewCommentEntry {
    pub reference: ForgeReviewCommentRef,
    pub author: ForgeUser,
    pub created_at: Option<String>,
    pub position: Option<ForgeReviewCommentPosition>,
    pub node_id: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ForgeReviewCommentData {
    Published(ForgeReviewPage<ForgeReviewCommentEntry>),
    DraftReviews(ForgeReviewPage<ForgeReviewCommentEntry>),
    DraftNotes(ForgeReviewPage<ForgeReviewCommentEntry>),
}

impl ForgeReviewCommentAction {
    pub fn requires_native_id(&self) -> bool {
        matches!(self, Self::Create { .. } | Self::CreateDraftReview { .. } | Self::CreateDraftNote { .. })
    }
}
