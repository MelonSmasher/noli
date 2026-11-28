//! Optional repository coordination. A domain is not a fence across partitions.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeRepositoryRef, PreferenceSource, TaskAdmission, TaskAssociation, TaskAttemptId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCoordinatorSelection {
    pub domain_id: String,
    pub coordinator_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCoordinationBinding {
    pub selection: TaskCoordinatorSelection,
    pub controller_id: String,
    pub association: TaskAssociation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskDomainTransition { Initial, VerifiedStop, Separate }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCoordinationDomain {
    pub repository: ForgeRepositoryRef,
    pub selection: TaskCoordinatorSelection,
    pub predecessor: Option<TaskCoordinatorSelection>,
    pub transition: TaskDomainTransition,
    pub revision: u64,
    pub created_ms: i64,
    /// Durable admission stop, not evidence that a previously admitted writer stopped.
    pub stopped_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCoordinatedAttempt {
    pub domain_id: String,
    pub coordinator_id: String,
    pub controller_id: String,
    pub association: TaskAssociation,
    pub admission: TaskAdmission,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCoordinationStatus {
    pub domain: TaskCoordinationDomain,
    /// Holds the repository-wide default slot, including uncertain/recovering work.
    pub writer: Option<TaskCoordinatedAttempt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCoordinationObservation {
    pub status: TaskCoordinationStatus,
    pub observed_ms: i64,
    /// False means cached evidence, never permission to admit delegated work.
    pub reachable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskCoordinationSnapshot {
    pub repository: ForgeRepositoryRef,
    pub selected: Option<TaskCoordinatorSelection>,
    pub source: PreferenceSource,
    pub conflict: bool,
    pub domains: Vec<TaskCoordinationObservation>,
    pub unavailable_domains: Vec<TaskCoordinatorSelection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskDomainCreation {
    Initial,
    /// The server reads the old coordinator's durable stop, never a supplied receipt.
    Takeover { predecessor: TaskCoordinatorSelection },
    /// Explicit acknowledgement preserves the old domain as potentially concurrent.
    Separate { predecessor: TaskCoordinatorSelection, acknowledge_overlap: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskCoordinationRequest {
    Inspect { repository: ForgeRepositoryRef },
    Create { repository: ForgeRepositoryRef, request_id: String, name: String, creation: TaskDomainCreation },
    Status { repository: ForgeRepositoryRef, selection: TaskCoordinatorSelection },
    StopAdmissions { repository: ForgeRepositoryRef, selection: TaskCoordinatorSelection, expected_revision: u64 },
    StopWriter { repository: ForgeRepositoryRef, selection: TaskCoordinatorSelection, attempt_id: TaskAttemptId, expected_revision: u64 },
    /// Peer-only. Controller provenance comes from the authenticated Mesh session.
    Admit { repository: ForgeRepositoryRef, selection: TaskCoordinatorSelection, association: TaskAssociation },
    /// Peer-only. The coordinator reads the owning runtime's real179 stop state.
    ReconcileStop { repository: ForgeRepositoryRef, selection: TaskCoordinatorSelection, attempt_id: TaskAttemptId },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum TaskCoordinationResponse {
    Snapshot(TaskCoordinationSnapshot),
    Status(TaskCoordinationStatus),
    Admission(TaskCoordinatedAttempt),
}

impl TaskCoordinationRequest {
    pub fn meta(&self) -> crate::CommandMeta {
        use crate::{Effect, Scope};
        let (effect, scope) = match self {
            Self::Inspect { .. } | Self::Status { .. } => (Effect::Read, Scope::Read),
            Self::Admit { .. } | Self::ReconcileStop { .. } | Self::StopWriter { .. } => (Effect::Ephemeral, Scope::Operate),
            Self::Create { .. } | Self::StopAdmissions { .. } => (Effect::Ephemeral, Scope::Admin),
        };
        crate::CommandMeta { name: "tasks.coordination", effect, scope, target: crate::Target::Server }
    }
}
