//! Bridge-backed child lifecycle and control contract.
//!
//! These vocabularies come from the OMP bridge and grow with it, ahead of
//! older clients: a value this build doesn't know decodes as `Unknown`
//! rather than failing the frame that carries it.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChildState {
    Running,
    Idle,
    Parked,
    Terminated,
    #[default]
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChildKind {
    Main,
    Sub,
    Advisor,
    #[default]
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BridgeApi {
    Public,
    Internal,
    #[serde(rename = "main-only-v1")]
    MainOnlyV1,
    #[serde(rename = "session-v1")]
    SessionV1,
    #[serde(rename = "native-provenance-v1")]
    NativeProvenanceV1,
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BridgeReason {
    ExportMissing,
    ToolMissing,
    HookChanged,
    RuntimeFailure,
    NotReady,
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BridgeCapability {
    pub available: bool,
    pub api: BridgeApi,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<BridgeReason>,
}
pub type BridgeCapabilities = BTreeMap<String, BridgeCapability>;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryStatus {
    Complete,
    Skipped,
    Inconclusive,
    Unavailable,
    None,
    NotRequested,
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryReason {
    HostDeclined,
    PreviouslyDeclined,
    NoScanEvidence,
    LookupFailed,
    CapabilityUnavailable,
    NoRoot,
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiscoveryReport {
    pub status: DiscoveryStatus,
    pub reason: Option<DiscoveryReason>,
    pub detail: String,
    pub restored: Vec<String>,
    pub pending: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DefinitionSource {
    Bundled,
    User,
    Project,
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentDefinition {
    pub name: String,
    pub description: String,
    pub source: DefinitionSource,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentsListResult {
    pub agents: Vec<crate::SubagentInfo>,
    pub capabilities: BridgeCapabilities,
    pub discovery: DiscoveryReport,
    pub definitions: Vec<AgentDefinition>,
}
/// A bounded transcript page, ordered oldest to newest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentOutput {
    #[serde(alias = "agentId")]
    pub agent_id: String,
    pub text: String,
    /// Role boundaries into `text` (UTF-16 offsets), never inferred from Markdown.
    pub spans: Vec<AgentOutputSpan>,
    /// Exclusive upper line bound for the next older page; `None` at the beginning.
    #[serde(alias = "nextOffset")]
    pub next_offset: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentOutputSpan {
    pub id: String,
    pub role: String,
    pub tool: Option<String>,
    pub created_ms: i64,
    pub start: u32,
    pub end: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentQueued {
    pub queued: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentTurnResult {
    pub output: String,
    #[serde(alias = "exitCode")]
    pub exit_code: Option<i32>,
    pub aborted: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KillMode {
    Live,
    Parked,
    #[serde(other)]
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentKillResult {
    pub killed: bool,
    pub mode: KillMode,
}
