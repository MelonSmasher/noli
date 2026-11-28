//! Explicit peer delegation. These DTOs never contain credentials or raw HTTP requests.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeAccountId, ForgeApprovalOwner, ForgeApprovalView, ForgeIssueData, ForgeIssueRead,
    ForgeMutationRecord, ForgeOriginId, ForgeRepositoryRef, ForgeWriteClass, ForgeWriteProposal};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProxyRoute {
    pub owner_machine: String,
    pub grant_id: String,
    pub repository: ForgeRepositoryRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProxyRouteRecord {
    pub thread_id: String,
    pub revision: u64,
    pub route: Option<ForgeProxyRoute>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProxyOperation { ReadIssues, Write { class: ForgeWriteClass } }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProxyGrantRequest {
    pub peer: String,
    pub origin: ForgeOriginId,
    pub account: ForgeAccountId,
    pub repositories: Vec<ForgeRepositoryRef>,
    pub operations: Vec<ForgeProxyOperation>,
    pub expires_ms: i64,
}

/// Immutable owner-issued scope. Revocation never broadens or rewrites this scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProxyGrant {
    pub grant_id: String,
    pub owner_server: String,
    pub owner_machine: String,
    pub controller_generation: String,
    pub scope: ForgeProxyGrantRequest,
    pub origin_revision: u64,
    pub authorization_generation: u64,
    pub created_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProxyGrantRecord { pub grant: ForgeProxyGrant, pub revoked_ms: Option<i64> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProxyIssues {
    pub grant: ForgeProxyGrant,
    pub context: crate::ForgeCacheContext,
    pub data: ForgeIssueData,
}

/// Captured by the calling server from an authenticated session, not from tool arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProxyCall {
    pub grant_id: String,
    pub caller: ForgeApprovalOwner,
    /// Original native owner, freshly captured and held alongside a deciding human's authority.
    /// Only the authenticated source server populates this; the receiver matches durable provenance.
    pub original: Option<ForgeApprovalOwner>,
    pub repository: ForgeRepositoryRef,
    pub request: ForgeProxyAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProxyAction {
    ReadIssues { read: ForgeIssueRead },
    Propose { command_id: String, proposal: ForgeWriteProposal, expires_ms: i64 },
    /// Native host-tool intent. The owner resolves it to an exact proposal before approval.
    ProposeTool { command_id: String, proposal: crate::ForgeWriteToolProposal, expires_ms: i64 },
    Operation { operation_id: String },
    Approval { operation_id: String },
    WriteStatus { operation_id: String },
    Decide { answer: crate::ForgeApprovalAnswer },
    Dispatch { operation_id: String, authorization: crate::ForgeDispatchAuthorization },
    Reconcile { operation_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProxyRequest {
    Grant { scope: ForgeProxyGrantRequest },
    Revoke { grant_id: String },
    Grants { after: Option<String> },
    SetRoute { thread_id: String, route: Option<ForgeProxyRoute> },
    Route { thread_id: String },
    Invoke { thread_id: String, request: ForgeProxyAction },
    InspectGrant { grant_id: String },
    /// Mesh ingress only. The receiving server compares caller.machine_id to the TLS peer.
    Call { call: ForgeProxyCall },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", content = "data", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProxyResponse {
    Grant(ForgeProxyGrantRecord),
    Grants { grants: Vec<ForgeProxyGrantRecord>, next: Option<String> },
    Issues(ForgeProxyIssues),
    Approval(ForgeApprovalView),
    Operation(ForgeMutationRecord),
    WriteStatus(crate::ForgeWriteStatusResponse),
    Route(ForgeProxyRouteRecord),
    Decision(crate::ForgeApprovalRecord),
}
