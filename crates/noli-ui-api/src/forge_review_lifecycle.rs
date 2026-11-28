//! Typed lifecycle and metadata changes admitted through the review mutation journal.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeReviewLockReason { OffTopic, TooHeated, Resolved, Spam }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReviewMergeAfter {
    Clear,
    At { timestamp: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReviewMergeOptions {
    Github { maintainer_can_modify: bool },
    Gitlab {
        squash: Option<bool>,
        remove_source_branch: Option<bool>,
        allow_collaboration: Option<bool>,
        merge_after: Option<ForgeReviewMergeAfter>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReviewLifecycleAction {
    SetState { closed: bool },
    /// GitLab only. Requires project-owner or administrator permission.
    Delete,
    /// Both providers support discussion locking. A lock reason is GitHub-only.
    SetLocked { locked: bool, reason: Option<ForgeReviewLockReason> },
    /// GitHub update-branch or GitLab rebase, pinned to the journal's head revision.
    UpdateBranch,
    GithubRevert { title: String, body: String, draft: bool },
    /// Revert the merged commit into an existing branch at the displayed target SHA.
    GitlabRevert { branch: String, expected_target_sha: String },
    SetSubscription { subscribed: bool },
    /// GitLab only. Completing requires the exact pending todo selected by the user.
    SetTodo { pending: bool, todo_id: Option<String> },
    /// Replaces the complete label set, including clearing it with an empty list.
    SetLabels { labels: Vec<String> },
    /// GitHub logins or GitLab numeric user IDs. Replaces the complete assignee set.
    SetAssignees { users: Vec<String> },
    /// GitHub milestone number or GitLab global milestone ID; None clears it.
    SetMilestone { milestone: Option<String> },
    SetMergeOptions { options: ForgeReviewMergeOptions },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewLifecycleState {
    pub subscribed: bool,
    /// Pending native todo IDs owned by the selected acting account, empty on GitHub.
    pub pending_todo_ids: Vec<String>,
}
