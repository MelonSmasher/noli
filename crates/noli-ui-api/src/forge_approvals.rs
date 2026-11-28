//! Payload-bound forge write capabilities. These records describe authority; deserializing
//! one never authenticates its sender. Only server-derived owners and user decisions enter Core.
//!
//! The required journal cutover uses `ForgeMutationIdentity.owner: ForgeMutationOwner`.
//! Historical `session_id` records decode as Rpc without rewriting their stored identity.
//! Native ownership never uses an RPC session sentinel or fabricated Caller.
//! InputDock integration must bind answers to `operation_id` and `digest`, retain the journal
//! identity in history, and route server-owned answers without synthesizing native input events.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeActingIdentity, ForgeCacheContext, ForgeMutationPayload, ForgeMutationRecord, ForgeResourceHandle, ForgeMutationPrecondition};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeApprovalController {
    pub controller_id: String,
    /// Opaque Mesh pairing generation, not a numeric sequence.
    pub generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMutationOwner {
    Rpc { session_id: String },
    Native {
        binding_id: String, native_session_id: String, process_generation: i64,
        /// The subagent of this native session that proposed the write; absent
        /// for the main agent. The adapter verified it against the live native
        /// subagent lifecycle. It narrows attribution, never widens authority.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requester: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeApprovalSubject {
    Thread { thread_id: String },
    RepositoryHuman { repository: crate::ForgeRepositoryRef },
    Remote { grant: Box<crate::ForgeProxyGrant>, caller: Box<ForgeApprovalOwner>, repository: crate::ForgeRepositoryRef },
}
impl ForgeApprovalSubject {
    pub fn thread_id(&self) -> Option<&str> {
        match self { Self::Thread { thread_id } => Some(thread_id), Self::RepositoryHuman { .. } | Self::Remote { .. } => None }
    }
}

/// Server and machine IDs come from Runtime, never model tool arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeApprovalOwner {
    pub server_id: String,
    pub machine_id: String,
    pub subject: ForgeApprovalSubject,
    pub controller: Option<ForgeApprovalController>,
    pub principal: ForgeMutationOwner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeApprovalTier { LowImpact, Operation, Highest, Destructive }

/// Policy classes include operations whose provider implementation is not yet exposed.
/// An unsupported payload cannot reach this enum through a generic provider request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeWriteClass {
    Comment, Labels, Assignees, Fields, CreateIssue, CreateReview, Review,
    Merge, Close, Release, Tag, Ci, ManualJob, DeploymentApproval, Delete,
    CiTrigger, CiCancel, CiRetry, Variables,
    RepositoryAdmin,
}
impl ForgeWriteClass {
    pub fn of(payload: &ForgeMutationPayload) -> Self {
        match payload {
            ForgeMutationPayload::RepositoryAdmin { .. } => Self::RepositoryAdmin,
            ForgeMutationPayload::Board { .. } => Self::Fields,
            ForgeMutationPayload::WorkItem { mutation } => match mutation {
                crate::ForgeWorkItemMutation::Delete { .. } => Self::Delete,
                crate::ForgeWorkItemMutation::Create { .. } => Self::CreateIssue,
                crate::ForgeWorkItemMutation::Update { .. } => Self::Fields,
            },
            ForgeMutationPayload::Metadata { mutation } => if mutation.destructive() { Self::Delete } else { Self::Fields },
            ForgeMutationPayload::Projects { operation } => if operation.is_destructive() { Self::Delete } else { Self::Fields },
            ForgeMutationPayload::Decompose { .. } => Self::CreateIssue,
            ForgeMutationPayload::Variables { operation } => match operation {
                crate::ForgeVariableWrite::Delete { .. } => Self::Delete,
                _ => Self::Variables,
            },
            ForgeMutationPayload::Review { action: crate::ForgeReviewAction::Lifecycle { change: crate::ForgeReviewLifecycleAction::Delete } }
            | ForgeMutationPayload::Review { action: crate::ForgeReviewAction::Comment { change: crate::ForgeReviewCommentAction::Delete { .. } | crate::ForgeReviewCommentAction::DeleteDraftReview { .. } | crate::ForgeReviewCommentAction::DeleteDraftNote { .. } } } => Self::Delete,
            ForgeMutationPayload::Review { .. } => Self::Review,
            ForgeMutationPayload::Issue { mutation } => match mutation {
                crate::ForgeIssueMutation::Gitlab {mutation} => match mutation {
                    crate::ForgeGitlabIssueMutation::Create {..} => Self::CreateIssue,
                    crate::ForgeGitlabIssueMutation::DeleteIncident {..} | crate::ForgeGitlabIssueMutation::TimeTracking {change:crate::ForgeIssueTimeChange::ResetEstimate {..}|crate::ForgeIssueTimeChange::ResetSpent {..},..} => Self::Delete,
                    _ => Self::Fields,
                },
                crate::ForgeIssueMutation::DeleteOwnAttachment {..} => Self::Delete,
                crate::ForgeIssueMutation::Create { .. } => Self::CreateIssue,
                crate::ForgeIssueMutation::DeleteOwnComment { .. } => Self::Delete,
                crate::ForgeIssueMutation::Lifecycle {operation:crate::ForgeIssueLifecycleMutation::Delete {..} | crate::ForgeIssueLifecycleMutation::Transfer {..}} => Self::Delete,
                crate::ForgeIssueMutation::Comment { .. } | crate::ForgeIssueMutation::EditOwnComment { .. } => Self::Comment,
                crate::ForgeIssueMutation::AddLabels { .. } | crate::ForgeIssueMutation::RemoveLabel { .. } => Self::Labels,
                crate::ForgeIssueMutation::Assignees { .. } => Self::Assignees,
                crate::ForgeIssueMutation::State { .. } | crate::ForgeIssueMutation::Close { .. } => Self::Close,
                _ => Self::Fields,
            },
            ForgeMutationPayload::Ci { action } => match action {
                crate::ForgeCiAction::PlaySchedule { .. } | crate::ForgeCiAction::TriggerWorkflow { .. } | crate::ForgeCiAction::TriggerPipeline { .. } => Self::CiTrigger,
                crate::ForgeCiAction::CancelRun { .. } | crate::ForgeCiAction::CancelJob { .. } | crate::ForgeCiAction::ForceCancelRun { .. } | crate::ForgeCiAction::ForceCancelJob { .. } => Self::CiCancel,
                crate::ForgeCiAction::RetryRun { .. } | crate::ForgeCiAction::RetryJob { .. } | crate::ForgeCiAction::RetryRunDebug { .. } | crate::ForgeCiAction::RetryJobDebug { .. } => Self::CiRetry,
                crate::ForgeCiAction::DeleteRun { .. } => Self::Delete,
                crate::ForgeCiAction::SetWorkflowEnabled { enabled:true,.. } => Self::CiTrigger,
                crate::ForgeCiAction::SetWorkflowEnabled { enabled:false,.. } => Self::CiCancel,
                crate::ForgeCiAction::PlayJob { .. } => Self::ManualJob,
                crate::ForgeCiAction::ApproveEnvironment { .. } => Self::DeploymentApproval,
                crate::ForgeCiAction::DeleteCache { .. } => Self::Delete,
            },
            ForgeMutationPayload::Distribution { operation } => match operation {
                crate::ForgeDistributionWrite::CreateSecureFile { .. } | crate::ForgeDistributionWrite::UploadPackage { .. } | crate::ForgeDistributionWrite::UploadContainer { .. } | crate::ForgeDistributionWrite::FetchPackage { .. } | crate::ForgeDistributionWrite::FetchArtifactPackage { .. } => Self::Release,
                _ => Self::Delete,
            },
            ForgeMutationPayload::Release { operation } => match operation {
                crate::ForgeReleaseWrite::DeleteAsset { .. } | crate::ForgeReleaseWrite::DeleteRelease { .. } | crate::ForgeReleaseWrite::DeleteTag { .. } => Self::Delete,
                crate::ForgeReleaseWrite::LocalTag { .. } | crate::ForgeReleaseWrite::PushTag { .. } | crate::ForgeReleaseWrite::ServerUnsignedTag { .. } => Self::Tag,
                _ => Self::Release,
            },
            ForgeMutationPayload::Comment { .. } => Self::Comment,
            ForgeMutationPayload::SetLabels { .. } => Self::Labels,
            ForgeMutationPayload::SetAssignees { .. } => Self::Assignees,
            ForgeMutationPayload::SetFields { .. } => Self::Fields,
            ForgeMutationPayload::CreateIssue { .. } => Self::CreateIssue,
            ForgeMutationPayload::CreateReview { .. } => Self::CreateReview,
            ForgeMutationPayload::Merge { .. } => Self::Merge,
        }
    }
    pub fn tier(self) -> ForgeApprovalTier {
        match self {
            Self::Comment | Self::Labels | Self::Assignees => ForgeApprovalTier::LowImpact,
            Self::ManualJob | Self::DeploymentApproval | Self::Variables => ForgeApprovalTier::Highest,
            Self::Delete | Self::Merge | Self::CiCancel | Self::RepositoryAdmin => ForgeApprovalTier::Destructive,
            Self::Fields | Self::CreateIssue | Self::CreateReview | Self::Review | Self::Close
                | Self::Release | Self::Tag | Self::Ci | Self::CiTrigger | Self::CiRetry => ForgeApprovalTier::Operation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeApprovalBinding {
    pub operation_id: String,
    pub digest: String,
    pub owner: ForgeApprovalOwner,
    pub prepared_revision: u64,
    pub tier: ForgeApprovalTier,
    pub created_ms: i64,
    /// A hard deadline, including operations already waiting for transport admission.
    pub expires_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeApprovalState { Pending, Approved, Denied, Cancelled, Revoked, Consumed }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeApprovalDecision {
    Approve { destructive_confirmation: Option<ForgeDestructiveConfirmation> },
    Deny,
}
/// Generic `confirmed: true` is not a destructive-operation acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeDestructiveConfirmation { pub operation_id: String, pub digest: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeApprovalAnswer {
    pub operation_id: String,
    pub digest: String,
    pub decision: ForgeApprovalDecision,
}

/// A thread approval mode that decided an operation without a human answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeApprovalPolicy { Yolo }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeApprovalReceipt {
    /// The deciding authenticated user, or the owning native principal for a policy decision.
    pub user: ForgeApprovalOwner,
    pub answer: ForgeApprovalAnswer,
    pub decided_ms: i64,
    /// Present only when the thread's approval mode decided the operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<ForgeApprovalPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeApprovalRecord {
    pub binding: ForgeApprovalBinding,
    pub state: ForgeApprovalState,
    pub receipt: Option<ForgeApprovalReceipt>,
    pub consumed_ms: Option<i64>,
    /// The exact consumed capability, retained after grant revocation or restart.
    pub authorization: Option<ForgeDispatchAuthorization>,
}

/// One low-impact class on the source operation's linked issue or review. No wildcard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWriteGrant {
    pub grant_id: String,
    /// Immutable mint provenance; replay never reinterprets a later source state.
    pub source_operation_id: String,
    pub source_digest: String,
    pub owner: ForgeApprovalOwner,
    pub issuer: ForgeApprovalOwner,
    pub actor: ForgeActingIdentity,
    pub context: ForgeCacheContext,
    /// Derived by Core from the immutable source, never supplied by the mint caller.
    pub resources: Vec<ForgeResourceHandle>,
    pub class: ForgeWriteClass,
    pub max_operations: u32,
    pub created_ms: i64,
    pub expires_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWriteGrantRecord {
    pub grant: ForgeWriteGrant,
    pub consumed: u32,
    pub revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWriteGrantPage {
    pub grants: Vec<ForgeWriteGrantRecord>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeDispatchAuthorization { Approval, Grant { grant_id: String } }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeApprovalView {
    pub operation: ForgeMutationRecord,
    pub approval: ForgeApprovalRecord,
    pub grant_class: Option<ForgeWriteClass>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeApprovalInput {
    pub subject: ForgeApprovalSubject,
    pub created_ms: i64,
    pub body: crate::TimelineBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeApprovalInputPage {
    pub inputs: Vec<ForgeApprovalInput>,
    pub next: Option<crate::ForgeMutationCursor>,
}

/// Admission is never an upstream mutation result, even when a bounded grant exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeApprovalAdmission { PendingApproval { operation_id: String } }

/// Model input contains only intent. There are no role, controller, grant, owner or actor fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWriteProposal {
    pub target: ForgeResourceHandle,
    pub payload: ForgeMutationPayload,
    pub precondition: ForgeMutationPrecondition,
}

/// The service derives repository, owner, actor, class and linked target from this operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWriteGrantRequest {
    pub operation_id: String,
    pub digest: String,
    pub max_operations: u32,
    pub expires_ms: i64,
}

/// Trusted review metadata captured before approval and compared again before dispatch.
/// The journal's Head precondition uses `expected: Option<ForgeMergeExpectation>` only
/// to represent old history honestly. An absent expectation cannot authorize a new send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMergeExpectation {
    pub head_repository: crate::ForgeRepositoryRef,
    pub head_ref: String,
    pub target_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeApprovalsRequest {
    Prepare { proposal: ForgeWriteProposal },
    Reconcile { operation_id: String },
    Read { operation_id: String },
    History { cursor: Option<crate::ForgeMutationCursor> },
    Decide { answer: ForgeApprovalAnswer },
    ListGrants { after: Option<String> },
    IssueGrant { request: ForgeWriteGrantRequest },
    RevokeGrant { grant_id: String },
    Revoke { operation_id: String },
    Dispatch { operation_id: String, authorization: ForgeDispatchAuthorization },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
pub enum ForgeApprovalsResponse {
    Approval(ForgeApprovalView),
    History(ForgeApprovalInputPage),
    Decision(ForgeApprovalRecord),
    Grants(ForgeWriteGrantPage),
    Grant(ForgeWriteGrantRecord),
    Revoked,
    Operation(ForgeMutationRecord),
}
