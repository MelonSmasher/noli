//! Exact merge observations. A preview is not permission to send a write.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCiCheck, ForgeCiRequirements, ForgeResourceHandle, ForgeUser};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeMergeMethod { Merge, Squash, Rebase, FastForward }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeMergeMode { Merge, Enqueue }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMergeAction {
    pub head_sha: String,
    pub target_ref: String,
    pub method: ForgeMergeMethod,
    pub mode: ForgeMergeMode,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMergeRevision {
    pub head_sha: String,
    pub target_ref: String,
    pub target_sha: String,
    pub head_ref: String,
    pub head_repository_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMergeSyntheticRevision {
    pub sha: String,
    pub head_sha: String,
    pub target_sha: String,
    pub queue_entry_id: Option<String>,
    pub pipeline: Option<ForgeResourceHandle>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMergeSnapshot {
    pub revision: ForgeMergeRevision,
    pub action: ForgeMergeAction,
    /// Canonical native rules and approvals, not a timestamp or client assertion.
    pub protection_digest: String,
    pub approval_digest: String,
    pub required_approvals: u32,
    pub requirements: ForgeCiRequirements,
    pub checks: Vec<ForgeCiCheck>,
    pub ci_digest: String,
    pub synthetic: Option<ForgeMergeSyntheticRevision>,
    pub actor_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMergePreview {
    pub target: ForgeResourceHandle,
    pub actor: ForgeUser,
    pub snapshot: ForgeMergeSnapshot,
    pub blockers: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMergeReceipt {
    pub mode: ForgeMergeMode,
    pub head_sha: String,
    pub target_ref: String,
    pub merge_sha: Option<String>,
    pub queue_entry_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMergePreviewRequest { pub target: ForgeResourceHandle, pub action: ForgeMergeAction }

/// Read-only attention evidence. None of these states authorizes a merge or enqueue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeMergeReadiness {
    Ready {
        revision: ForgeMergeRevision,
        protection_digest: String,
        approval_digest: String,
        ci_digest: String,
        required_approvals: u32,
        synthetic: Option<ForgeMergeSyntheticRevision>,
    },
    Blocked { revision: ForgeMergeRevision, checks_ready: bool, approvals_ready: bool, reasons: Vec<String> },
    Unknown { reason: String },
}
