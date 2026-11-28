//! `noli_forge_status`: the session's forge binding, without provider content or secrets.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeAccountId, ForgeKind, ForgeOriginId, ForgeWriteClass, StableRepositoryId};

/// The tool takes no arguments: Noli derives the binding from the calling session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeStatusRequest {}
impl ForgeStatusRequest {
    pub fn model_parameters() -> Result<serde_json::Value, serde_json::Error> {
        let mut schema = schemars::schema_for!(Self);
        schema.insert("type".into(), serde_json::Value::String("object".into()));
        serde_json::to_value(schema)
    }
}

/// Whether Noli can act for this session's repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeBindingState {
    /// The selected account is signed in and current.
    SignedIn,
    /// The selected account must sign in again in Noli.
    NeedsSignIn,
    /// The selected account was revoked or signed out.
    Revoked,
    /// The repository is configured, but no acting account is selected.
    NoAccount,
    /// Noli has no configured forge host or repository for this workspace.
    Unconfigured,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeStatusRepository {
    pub provider: ForgeKind,
    pub origin: ForgeOriginId,
    /// The forge's web address.
    pub web_base: String,
    /// The repository path, e.g. `group/project`, when Noli knows it.
    pub path: Option<String>,
    pub id: StableRepositoryId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeStatusAccount {
    pub account: ForgeAccountId,
    pub login: String,
}

/// Who called: the main agent, a subagent of its session, or the advisor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeStatusCaller { Main, Child { agent_id: String }, Advisor }

/// How the thread decides forge writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeWriteApproval {
    /// Yolo approval mode decides proposals automatically and grants CI log and
    /// report reads without a dock question.
    Automatic,
    /// A person approves each proposal in Noli.
    Human,
    /// This caller cannot propose writes.
    Unavailable,
}

/// A provider rate-limit window Noli last observed. Absent windows are unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRateLimit {
    /// `rest`, `search` or `graphql`.
    pub budget: String,
    pub remaining: u32,
    pub limit: u32,
    pub reset_in_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeSessionStatus {
    pub state: ForgeBindingState,
    /// Why the binding is not usable, when it isn't.
    pub detail: Option<String>,
    pub repository: Option<ForgeStatusRepository>,
    pub account: Option<ForgeStatusAccount>,
    pub caller: ForgeStatusCaller,
    /// `noli_forge_read_v1` resource classes this caller may read now.
    /// `log` and `report` content also needs a person's grant in the message
    /// dock, unless `write_approval` is `automatic` (Yolo).
    pub reads: Vec<String>,
    /// Write classes this caller may propose through `noli_forge_write_v1`.
    pub writes: Vec<ForgeWriteClass>,
    pub write_approval: ForgeWriteApproval,
    pub rate_limits: Vec<ForgeRateLimit>,
}
