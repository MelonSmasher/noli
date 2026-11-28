//! Local writer admission and linked histories. These records do not grant thread context access.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeIssueCommitRef, ForgeResourceHandle, TaskAssociation, TaskAttempt, TaskAttemptId};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskAttemptRole { #[default] Writer, Reviewer, Researcher }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskAdmissionState { Reserved, Active, Stopping, RecoveryRequired, Stopped, Released }
impl TaskAdmissionState {
    pub fn holds_slot(self) -> bool { !matches!(self, Self::Stopped | Self::Released) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAdmission {
    pub attempt_id: TaskAttemptId,
    pub role: TaskAttemptRole,
    pub state: TaskAdmissionState,
    /// Monotone CAS fence. Restart never grants a new writer by elapsed time alone.
    pub revision: u64,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAttemptEndpoint {
    pub server_id: String,
    pub association: TaskAssociation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskHandoffContext {
    /// Linking identity alone never authorizes reading either transcript.
    IdentityOnly,
    /// Existing #10 capability, scoped to the destination thread and binding.
    Reference { reference_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskHandoff {
    pub handoff_id: String,
    pub source: TaskAttemptEndpoint,
    pub destination: TaskAttemptEndpoint,
    pub context: TaskHandoffContext,
    /// A source stop is evidence, not a partition-safe global writer fence.
    pub source_stop_revision: Option<u64>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskHandoffDelivery {
    pub handoff: TaskHandoff,
    pub peer_machine_id: String,
    pub peer_recorded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCiAcceptance {
    pub run: ForgeResourceHandle,
    pub head_sha: String,
    /// GitLab merged-result pipelines can test a different commit from the review head.
    pub run_sha: String,
    pub attempt: Option<u32>,
    pub conclusion: String,
    pub observed_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAcceptanceProvenance {
    pub attempt_id: TaskAttemptId,
    pub admission_revision: u64,
    pub commits: Vec<ForgeIssueCommitRef>,
    pub review: ForgeResourceHandle,
    pub ci_runs: Vec<TaskCiAcceptance>,
    pub observed_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAttemptHistory {
    pub attempt: TaskAttempt,
    pub admission: TaskAdmission,
    pub handoffs: Vec<TaskHandoffDelivery>,
    pub acceptance: Option<TaskAcceptanceProvenance>,
    pub snapshot: Option<crate::TaskSnapshotStatus>,
    pub lifecycle: Vec<crate::TaskSnapshotNotice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAttemptStopRequest { pub attempt_id: TaskAttemptId, pub expected_revision: u64 }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAttemptListRequest { pub issue: ForgeResourceHandle, pub before: Option<TaskAttemptId> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAttemptPage { pub attempts: Vec<TaskAttemptHistory>, pub next: Option<TaskAttemptId> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAttemptStatus { pub endpoint: TaskAttemptEndpoint, pub admission: TaskAdmission }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskHandoffRequest {
    pub handoff_id: String,
    pub source_machine_id: String,
    pub source_attempt_id: TaskAttemptId,
    pub destination_attempt_id: TaskAttemptId,
    pub context: TaskHandoffContext,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskAcceptanceRequest { pub attempt_id: TaskAttemptId, pub review: ForgeResourceHandle }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskContinueRequest {
    pub handoff_id: String,
    pub source_machine_id: String,
    pub source_attempt_id: TaskAttemptId,
    pub start: crate::TaskStartRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskContinueResult {
    pub attempt: TaskAttempt,
    pub handoff: TaskHandoffDelivery,
    pub peer_error: Option<String>,
}
