//! User-requested CI bytes and provider reports. No implicit model exposure.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeResourceHandle};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiDataSelection {
    pub run: ForgeResourceHandle,
    pub job: ForgeResourceHandle,
    pub sha: String,
    pub attempt: Option<u32>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiLogWindow { Range { offset: u64, length: u32 }, Tail { length: u32 } }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiDataAction {
    Log { window: ForgeCiLogWindow },
    Artifacts,
    DownloadArtifact { artifact_id: String },
    Reports,
    Junit { artifact_id: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiDataRequest { pub selection: ForgeCiDataSelection, pub action: ForgeCiDataAction }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeCiAvailability { Available, InProgress, Expired, Deleted, Missing, Unsupported, RangeUnavailable }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiLog {
    pub availability: ForgeCiAvailability,
    pub text: String,
    pub offset: u64,
    pub bytes: u64,
    pub total: Option<u64>,
    pub truncated: bool,
    pub redaction: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiArtifact {
    pub id: String,
    pub name: String,
    pub bytes: u64,
    pub availability: ForgeCiAvailability,
    /// GitHub lists artifacts at run scope, not reliably per historical attempt.
    pub scope: String,
    pub expires_ms: Option<i64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiArtifacts { pub items: Vec<ForgeCiArtifact>, pub complete: bool, pub limitation: Option<String> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiArchiveEntry { pub name: String, pub bytes: u64, pub directory: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiStoredArtifact {
    pub artifact: ForgeCiArtifact,
    /// Opaque account/context-partitioned cache ticket, never a path or executable URL.
    pub ticket: Option<String>,
    pub entries: Vec<ForgeCiArchiveEntry>,
    pub expanded_bytes: u64,
    pub retained_until_ms: Option<i64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeCiReportOutcome { Passed, Failed, Skipped, Unknown }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiReportItem {
    pub name: String,
    pub suite: Option<String>,
    pub outcome: ForgeCiReportOutcome,
    pub message: Option<String>,
    pub path: Option<String>,
    pub line: Option<u32>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiReports {
    pub availability: ForgeCiAvailability,
    pub source: String,
    pub items: Vec<ForgeCiReportItem>,
    pub complete: bool,
    /// None means absent or incomplete evidence, never passing.
    pub passed: Option<bool>,
    pub limitation: Option<String>,
    pub redaction: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "data", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiData { Log(ForgeCiLog), Artifacts(ForgeCiArtifacts), Artifact(ForgeCiStoredArtifact), Reports(ForgeCiReports) }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiDataResponse {
    pub context: ForgeCacheContext,
    pub selection: ForgeCiDataSelection,
    pub checked_ms: i64,
    pub data: ForgeCiData,
}
