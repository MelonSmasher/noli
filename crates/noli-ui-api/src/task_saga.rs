//! Durable issue-to-thread identity. Provider text is not a seed instruction.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeResourceHandle, ThreadSettings, Workspace};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct TaskAttemptId(pub String);
impl TaskAttemptId { pub fn as_str(&self) -> &str { &self.0 } }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskSagaPhase {
    Reserved, Branch, Worktree, Thread, Seed, Watcher, Active, Compensating, Compensated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskIssueProvenance {
    /// Original native issue identity. Verified moves never rewrite this baseline.
    pub issue: ForgeResourceHandle,
    pub context: ForgeCacheContext,
    pub snapshot_revision: String,
    pub fetched_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAssociation {
    pub attempt_id: TaskAttemptId,
    pub issue: ForgeResourceHandle,
    pub provenance: TaskIssueProvenance,
    pub machine_id: String,
    pub project_id: String,
    /// Allocated at reservation, before any filesystem operation.
    pub thread_id: String,
    pub workspace: Option<Workspace>,
}
impl TaskAssociation {
    /// Compare immutable association fields, not the current moved issue or published worktree.
    pub fn same_attempt(&self, other: &Self) -> bool {
        self.attempt_id == other.attempt_id && self.provenance == other.provenance
            && self.machine_id == other.machine_id && self.project_id == other.project_id
            && self.thread_id == other.thread_id && self.issue.origin == other.issue.origin
            && self.issue.account == other.issue.account && self.issue.kind == other.issue.kind
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAttempt {
    pub role: crate::TaskAttemptRole,
    pub association: TaskAssociation,
    pub phase: TaskSagaPhase,
    pub revision: u64,
    pub base: String,
    /// Captured native Git object; a moving base ref never changes this attempt.
    pub base_oid: String,
    pub branch: String,
    pub workspace_path: String,
    /// Persisted only after observing the exclusive branch creation succeed.
    pub branch_created: bool,
    pub worktree_created: bool,
    pub thread_created: bool,
    pub seed_created: bool,
    pub watcher_id: Option<String>,
    pub settings: ThreadSettings,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub blocked_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskStartRequest {
    pub project_id: String,
    #[serde(default)]
    pub role: crate::TaskAttemptRole,
    pub issue: ForgeResourceHandle,
    /// Full refs/heads or refs/remotes name, never a shell expression.
    pub base: String,
    pub settings: ThreadSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskWatcherInstall {
    pub association: TaskAssociation,
}
