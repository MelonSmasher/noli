//! Attempt publications do not mutate issue state or imply upstream closure.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeResourceHandle, TaskAssociation, TaskAttemptId};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProgressPolicy { Off, #[default] Ask, ScopedGrant }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicationKind { Progress, Outcome }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicationStatus {
    Off, Unchanged, AwaitingApproval, Denied, Pending, Published,
    ReconciliationRequired, Conflict,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskPublication {
    pub association: TaskAssociation,
    pub kind: PublicationKind,
    pub revision: u64,
    pub event_revision: u64,
    pub admission_revision: u64,
    pub status: PublicationStatus,
    pub desired_body: String,
    pub desired_digest: String,
    pub published_body: Option<String>,
    pub comment: Option<ForgeResourceHandle>,
    pub author_id: Option<String>,
    /// Durable command ID is reused if a crash occurs before approval preparation.
    pub command_id: String,
    pub operation_id: Option<String>,
    pub updated_ms: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskProgressPolicy {
    pub attempt_id: TaskAttemptId,
    pub policy: ProgressPolicy,
    pub revision: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskProgressRequest {
    Status { attempt_id: TaskAttemptId, kind: PublicationKind },
    SetPolicy { attempt_id: TaskAttemptId, expected_revision: u64, policy: ProgressPolicy },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskProgressResponse {
    Status {
        policy: TaskProgressPolicy,
        publication: Option<TaskPublication>,
        operation: Option<crate::ForgeApprovalView>,
        admission: crate::TaskAdmission,
        acceptance: Option<crate::TaskAcceptanceProvenance>,
    },
    Policy { policy: TaskProgressPolicy },
}
