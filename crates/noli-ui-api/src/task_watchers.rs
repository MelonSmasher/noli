//! Narrow watcher facts and controls. Provider text stays in scoped resource reads.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeIssueQuery, ForgeRepositoryRef, ForgeResourceHandle, ReviewWatchClass, TaskAttemptId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag="kind", rename_all="snake_case")]
pub enum WatchTarget {
    Issue { handle:ForgeResourceHandle },
    Ci { handle:ForgeResourceHandle },
    /// CI-only observation of a branch, tag, or provider merge-request ref.
    GitRef { repository:ForgeRepositoryRef, git_ref:String },
    Attempt { attempt_id:TaskAttemptId },
    Review { handle:ForgeResourceHandle, classes:Vec<ReviewWatchClass> },
    Backlog { repository:ForgeRepositoryRef, query:ForgeIssueQuery },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all="snake_case")]
pub enum WatchState {
    Active, Paused, Offline, Failed, Cancelled, Terminal,
    // Committed by an install or Resume and awaiting its post-commit source
    // validation. Never polled or woken; promoted to `active` or rolled back.
    Validating,
}
impl WatchState {
    pub fn name(self)->&'static str { match self { Self::Active=>"active",Self::Paused=>"paused",Self::Offline=>"offline",Self::Failed=>"failed",Self::Cancelled=>"cancelled",Self::Terminal=>"terminal",Self::Validating=>"validating" } }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all="kebab-case")]
pub enum WatchUntil { Ready, Green, PipelineSuccess, AnyChange }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all="snake_case")]
pub enum WatchOutcome { Met, Merged, Closed, Failed }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeWatchDetail {
    pub summary:String,
    pub link:Option<String>,
    pub needs_action:bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all="snake_case")]
pub enum EventClass { IssueState, IssueAssignment, IssueLabels, IssueMilestone, IssueDependencies, IssueContent, IssueClosed, IssueReopened, IssueTransferred, IssueUnavailable, IssuePermissionLost, IssueRestored, Comment, CiState, AttemptState, ReviewState, ReviewConflict }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all="snake_case")]
pub enum AuthorRole { VerifiedWriter, Allowlisted, Unknown, System }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchFact {
    /// SHA-256 of the native identity or a fixed field name.
    pub key:String,
    /// SHA-256 of normalized state. Never a provider body or label.
    pub digest:String,
    pub class:EventClass,
    pub role:AuthorRole,
    pub count:u32,
    pub actionable:bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchOwner {
    pub attempt_id:Option<TaskAttemptId>,
    /// None watches repository changes for non-model consumers such as the opt-in dispatcher.
    pub thread_id:Option<String>,
    pub project_id:String,
    pub context:ForgeCacheContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchEvent {
    pub sequence:i64,
    pub watch_id:String,
    pub attempt_id:Option<TaskAttemptId>,
    pub thread_id:Option<String>,
    pub target:WatchTarget,
    pub event_class:EventClass,
    pub author_role:AuthorRole,
    pub count:u32,
    pub observed_ms:i64,
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub native:Option<NativeWatchDetail>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchSummary {
    pub id:String,
    pub owner:WatchOwner,
    pub target:WatchTarget,
    pub state:WatchState,
    pub due_ms:i64,
    pub pending_events:u32,
    pub attention_events:u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all="snake_case")]
pub enum WatchAction { Pause, Resume, Stop }
