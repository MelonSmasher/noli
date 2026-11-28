//! Typed native OMP management, independent from Noli presentation preferences.
use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NativeSettingScope {
    Global,
    Machine,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum NativeSettingChange {
    Set { key: String, value: Value },
    Inherit { key: String },
    Default { key: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NativeSetting {
    pub key: String,
    pub label: String,
    pub description: String,
    pub category: String,
    pub common: bool,
    pub value_type: String,
    pub choices: Vec<Value>,
    pub value: Option<Value>,
    pub saved: Option<Value>,
    pub global: Option<Value>,
    pub default: Option<Value>,
    pub machine: Option<Value>,
    /// Override presence is independent of its value: OMP defaults may be unset.
    pub machine_override: bool,
    pub global_override: bool,
    pub candidates: Vec<NativeSettingCandidate>,
    pub provisional_author: Option<String>,
    pub source: String,
    pub sensitive: bool,
    pub portable: bool,
    pub requires_trust: bool,
    pub locked: Option<String>,
    pub applicability: String,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NativeSettingCandidate {
    pub author: String,
    pub sequence: u64,
    pub value: Option<Value>,
    pub mode: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NativeSettingsSnapshot {
    pub profile: String,
    pub runtime_version: Option<String>,
    pub revision: String,
    pub settings: Vec<NativeSetting>,
    pub sync: NativeSyncStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NativeSyncPeer {
    pub instance_id: String,
    pub name: String,
    pub authorized: bool,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NativeSyncStatus {
    pub group_id: Option<String>,
    pub peers: Vec<NativeSyncPeer>,
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub pending_profiles: Vec<String>,
    #[serde(default)]
    pub application_errors: BTreeMap<String, String>,
    /// `profile:key` for every accepted native setting not yet applied, so each
    /// key's completion changes the status. Absent from older servers.
    #[serde(default)]
    pub pending_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NativeResourceKind {
    Models,
    Agents,
    Skills,
    Rules,
    Commands,
    Prompts,
    Context,
    Watchdog,
    Hooks,
    Tools,
    Extensions,
    Plugins,
    Marketplaces,
    Mcp,
    Lsp,
    Dap,
    Themes,
    Keybindings,
    Environment,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NativeResource {
    pub kind: NativeResourceKind,
    pub path: String,
    pub name: String,
    pub origin: String,
    pub editable: bool,
    pub executable: bool,
    pub revision: String,
    pub content: Option<String>,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum NativeControlRequest {
    Settings,
    RuntimePaths,
    Apply { scope: NativeSettingScope, changes: Vec<NativeSettingChange>, expected: String, #[serde(default)] trust: bool },
    Resources { kind: NativeResourceKind },
    ReadResource { kind: NativeResourceKind, path: String },
    WriteResource { kind: NativeResourceKind, path: String, content: String, expected: Option<String>, trust: bool },
    RemoveResource { kind: NativeResourceKind, path: String, expected: String, confirmed: bool },
    ContentStatus,
    ContentPublish { kind: NativeResourceKind, path: String, expected: Option<String>, confirmed: bool },
    ContentAccept { kind: NativeResourceKind, path: String, author: String, sequence: u64, expected: Option<String>, confirmed: bool },
    ContentResolve { kind: NativeResourceKind, path: String, author: String, sequence: u64, confirmed: bool },
    ContentRemove { kind: NativeResourceKind, path: String, confirmed: bool },
    Workflow { workflow: String, parameters: BTreeMap<String, Value>, confirmed: bool },
    SyncStatus,
    SyncAuthorize { instance_id: String, group_id: String, confirmed: bool },
    SyncRevoke { instance_id: String },
    SyncResolve { change: NativeSettingChange }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum NativeControlResponse {
    Settings(NativeSettingsSnapshot),
    Resources(Vec<NativeResource>),
    Resource(NativeResource),
    Workflow(Value),
    Sync(NativeSyncStatus),
    Done,
}
