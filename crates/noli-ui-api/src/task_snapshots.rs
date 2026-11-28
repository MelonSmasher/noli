//! Provider observations are untrusted context, never replacement instructions.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeResourceHandle, ForgeUser, TaskAttemptId};

/// The issue's milestone assignment. Milestone state and due date belong to the milestone,
/// not the issue, so they are not snapshot content and never change its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSnapshotMilestone { pub id: String, pub title: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSnapshotContent {
    pub title: String,
    pub body: Option<String>,
    pub labels: Vec<String>,
    pub state: String,
    pub assignees: Vec<ForgeUser>,
    pub milestone: Option<TaskSnapshotMilestone>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSnapshotRevision { pub updated_ms: i64, pub content_hash: String }
impl TaskSnapshotRevision {
    pub fn key(&self) -> String { format!("{}:{}", self.updated_ms, self.content_hash) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskIssueSnapshot {
    pub attempt_id: TaskAttemptId,
    /// Zero is the immutable start snapshot. Later sequence numbers never replace it.
    pub sequence: u64,
    pub issue: ForgeResourceHandle,
    pub revision: TaskSnapshotRevision,
    pub content: TaskSnapshotContent,
    pub context: ForgeCacheContext,
    pub observed_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "field", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskSnapshotFieldDiff {
    Title { before: String, after: String },
    Body { before: Option<String>, after: Option<String> },
    Labels { before: Vec<String>, after: Vec<String> },
    State { before: String, after: String },
    Assignees { before: Vec<ForgeUser>, after: Vec<ForgeUser> },
    Milestone { before: Option<TaskSnapshotMilestone>, after: Option<TaskSnapshotMilestone> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskSnapshotLifecycle { Changed, Closed, Reopened, Transferred, Unavailable, PermissionLost, Restored }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskSnapshotAvailability { Available, Unavailable, PermissionLost }

/// Safe to deliver to the agent or dispatcher. No provider text, URLs or user identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSnapshotNotice {
    pub attempt_id: TaskAttemptId,
    pub thread_id: String,
    pub sequence: u64,
    pub snapshot_sequence: u64,
    pub revision: TaskSnapshotRevision,
    pub lifecycle: Vec<TaskSnapshotLifecycle>,
}

/// Human thread projection. Render every string as escaped provider context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSnapshotChange {
    pub notice: TaskSnapshotNotice,
    pub before_revision: TaskSnapshotRevision,
    pub fields: Vec<TaskSnapshotFieldDiff>,
    pub before_issue: ForgeResourceHandle,
    pub after_issue: ForgeResourceHandle,
    pub observed_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSnapshotStatus {
    pub attempt_id: TaskAttemptId,
    pub sequence: u64,
    pub snapshot_sequence: u64,
    pub request_sequence: u64,
    pub context: ForgeCacheContext,
    pub availability: TaskSnapshotAvailability,
    pub checked_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSnapshotTicket {
    pub attempt_id: TaskAttemptId,
    pub expected_sequence: u64,
    pub request_sequence: u64,
    pub context: ForgeCacheContext,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSnapshotObservation {
    pub ticket: TaskSnapshotTicket,
    pub checked_ms: i64,
    pub outcome: TaskSnapshotObserved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskSnapshotObserved {
    Issue { issue: crate::ForgeIssue },
    /// Only native location/move reads may construct this observation. The server
    /// re-admits the acting account to `context` before committing target content.
    MovedIssue { source: ForgeResourceHandle, issue: crate::ForgeIssue, context: ForgeCacheContext },
    /// A scoped 404 cannot distinguish deletion from a hidden private issue.
    Unavailable,
    PermissionLost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskSnapshotCommit {
    pub status: TaskSnapshotStatus,
    pub change: Option<TaskSnapshotChange>,
}
