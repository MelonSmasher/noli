//! Durable native write intents. Provider URLs are display-only; IDs carry authority.
use crate::{ForgeActingIdentity, ForgeCacheContext, ForgeResourceHandle, StableRepositoryId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMutationPayload {
    Issue {
        mutation: crate::ForgeIssueMutation,
    },
    WorkItem {
        mutation: crate::ForgeWorkItemMutation,
    },
    Board {
        mutation: crate::ForgeBoardMutation,
    },
    Metadata {
        mutation: crate::ForgeMetadataMutation,
    },
    Projects {
        operation: crate::ForgeProjectMutation,
    },
    Review {
        action: crate::ForgeReviewAction,
    },
    Ci {
        action: crate::ForgeCiAction,
    },
    Release {
        operation: crate::ForgeReleaseWrite,
    },
    Variables {
        operation: crate::ForgeVariableWrite,
    },
    RepositoryAdmin {
        operation: crate::ForgeRepositoryAdminWrite,
    },
    Distribution {
        operation: crate::ForgeDistributionWrite,
    },
    Decompose {
        batch: crate::ForgeDecomposition,
    },
    Comment {
        body: String,
    },
    CreateIssue {
        title: String,
        body: String,
    },
    CreateReview {
        title: String,
        body: String,
        head_repository: StableRepositoryId,
        head_ref: String,
        base_ref: String,
        draft: bool,
    },
    SetLabels {
        labels: Vec<String>,
    },
    SetAssignees {
        users: Vec<String>,
    },
    SetFields {
        title: Option<String>,
        body: Option<String>,
    },
    Merge {
        action: crate::ForgeMergeAction,
    },
}

// Journal identities can display legacy merges, but Prepare still uses the
// deserializable payload schema and rejects them as new write intents.
fn mutation_payload_view_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"anyOf": [ForgeMutationPayload::json_schema(generator), {
        "type": "object", "properties": {
            "kind": {"const": "historical_merge"}, "head_sha": {"type": "string"}
        }, "required": ["kind", "head_sha"], "additionalProperties": false
    }]})
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMutationPrecondition {
    Create,
    Metadata,
    Projects,
    ReviewCreation {
        selection: ForgeReviewSelection,
    },
    UpdatedAt {
        value: String,
    },
    Head {
        sha: String,
        expected: Option<crate::ForgeMergeExpectation>,
    },
    Labels {
        values: Vec<String>,
    },
    Assignees {
        values: Vec<String>,
    },
    Review {
        head_sha: String,
        base_sha: String,
        updated_at: String,
    },
    ExactMerge {
        snapshot: crate::ForgeMergeSnapshot,
    },
    Ci,
    Variables,
    Distribution,
    ReleaseLocal {
        workspace_path: String,
        signing_configuration_digest: String,
    },
    RepositoryAdmin {
        snapshot: crate::ForgeRepositoryAdminSnapshot,
    },
}

/// Locally observed remote selection, captured by Runtime before approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReviewSelection {
    pub project_id: Option<String>,
    pub workspace_path: String,
    pub branch: String,
    pub target: crate::RepositoryIdentity,
    pub head: crate::RepositoryIdentity,
    pub publish_remote: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeMutationState {
    Prepared,
    Dispatched,
    Acknowledged,
    Failed,
    Conflict,
    Unknown,
}
impl ForgeMutationState {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Acknowledged | Self::Failed | Self::Conflict)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMutationEvidence {
    Issue {
        evidence: crate::ForgeIssueWriteEvidence,
    },
    WorkItem {
        evidence: crate::ForgeWorkItemEvidence,
    },
    Board {
        value: crate::ForgeBoardWriteEvidence,
    },
    Metadata {
        evidence: crate::ForgeMetadataEvidence,
    },
    Projects {
        evidence: crate::ForgeProjectEvidence,
    },
    Review {
        receipt: crate::ForgeReviewReceipt,
    },
    ExactMerge {
        receipt: crate::ForgeMergeReceipt,
    },
    Ci {
        evidence: crate::ForgeCiActionEvidence,
    },
    ReleaseOperation(crate::ForgeReleaseEvidence),
    Variable {
        target: crate::ForgeVariableTarget,
    },
    RepositoryAdmin {
        evidence: crate::ForgeRepositoryAdminEvidence,
    },
    Distribution {
        evidence: crate::ForgeDistributionEvidence,
    },
    Decomposition {
        items: Vec<crate::ForgeDecompositionReceipt>,
    },
    Text {
        native_id: String,
        author_id: String,
        marker: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<ForgeResourceHandle>,
    },
    Labels {
        values: Vec<String>,
    },
    Assignees {
        values: Vec<String>,
    },
    Fields {
        title: Option<String>,
        body: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMutationIdentity {
    pub operation_id: String,
    pub command_id: String,
    pub subject: crate::ForgeApprovalSubject,
    /// Captured authenticated RPC or native attachment identity, never model authority.
    pub owner: crate::ForgeMutationOwner,
    pub actor: ForgeActingIdentity,
    pub context: ForgeCacheContext,
    pub target: ForgeResourceHandle,
    #[schemars(schema_with = "mutation_payload_view_schema")]
    pub payload: ForgeMutationPayload,
    pub payload_digest: String,
    pub precondition: ForgeMutationPrecondition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMutationRecord {
    pub identity: ForgeMutationIdentity,
    pub state: ForgeMutationState,
    pub revision: u64,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub evidence: Option<ForgeMutationEvidence>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMutationCursor {
    pub created_ms: i64,
    pub operation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMutationPage {
    pub operations: Vec<ForgeMutationRecord>,
    /// Continue after this key. None means the complete matching history was consumed.
    pub next: Option<ForgeMutationCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMutationsRequest {
    Prepare {
        target: ForgeResourceHandle,
        payload: ForgeMutationPayload,
        precondition: ForgeMutationPrecondition,
    },
    Reconcile {
        operation_id: String,
    },
    List {
        target: Option<ForgeResourceHandle>,
        cursor: Option<ForgeMutationCursor>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
pub enum ForgeMutationsResponse {
    Operation(ForgeMutationRecord),
    List(ForgeMutationPage),
}
