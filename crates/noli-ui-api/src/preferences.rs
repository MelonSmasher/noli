//! Durable Noli preferences. Machine paths, credentials and SDK settings are excluded.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceScope { Fleet, ThisMachine }

/// Fleet-wide decoration keyed by the persistent server identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MachineIcon { Apple, Windows, Linux, Laptop, Server, Cloud, Star, Shield, Folder, Layers }

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "field", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreferenceKey {
    DefaultWorkspace,
    SubmodulePolicy,
    AutoSettleOnMerge,
    AutoSettleOnClose,
    AutoSettleAfterDays,
    RefreshIntervalSecs,
    WorktreeOnDelete,
    WorktreeAfterDays,
    WorktreeOnMerge,
    WorktreeUnchanged,
    TaskDismissal,
    RemoteBranch { repository: String },
    ForgeRegistration { origin: crate::ForgeOriginId },
    TaskCoordinator { repository: crate::ForgeRepositoryRef },
    /// Nonsecret CI choices for the exact inspected repository and replicated account.
    CiInputPolicy { repository: crate::ForgeRepositoryRef, account: crate::ForgeAccountId },
    IssueFilters,
    TaskDispatcher { repository: String },
    MachineIcon { machine: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "field", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreferenceValue {
    DefaultWorkspace(crate::WorkspaceKind),
    SubmodulePolicy(crate::SubmodulePolicy),
    AutoSettleOnMerge(bool),
    AutoSettleOnClose(bool),
    AutoSettleAfterDays(Option<u32>),
    RefreshIntervalSecs(u32),
    WorktreeOnDelete(bool),
    WorktreeAfterDays(Option<u32>),
    WorktreeOnMerge(bool),
    WorktreeUnchanged(bool),
    TaskDismissal(u32),
    RemoteBranch(Option<String>),
    ForgeRegistration(Option<crate::ForgePublicRegistration>),
    TaskCoordinator(Option<crate::TaskCoordinatorSelection>),
    CiInputPolicy(crate::ForgeCiInputPolicy),
    IssueFilters(Vec<crate::SavedForgeIssueFilter>),
    TaskDispatcher(crate::TaskDispatcherPolicy),
    /// None selects Automatic rather than a browser-local override.
    MachineIcon(Option<MachineIcon>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreferenceDesired { Set(PreferenceValue), Default }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreferenceChange { Set(PreferenceValue), Default, Inherit }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreferenceEdit { pub key: PreferenceKey, pub change: PreferenceChange }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreferencesApply {
    pub expected: String,
    pub scope: PreferenceScope,
    pub edits: Vec<PreferenceEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreferenceCandidate {
    pub author: String,
    pub sequence: u64,
    pub desired: PreferenceDesired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceSource { ThisMachine, Fleet, Default, Conflict }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreferenceEntry {
    pub key: PreferenceKey,
    pub effective: PreferenceValue,
    pub default_value: PreferenceValue,
    pub source: PreferenceSource,
    pub local: Option<PreferenceDesired>,
    pub fleet: Option<PreferenceDesired>,
    pub candidates: Vec<PreferenceCandidate>,
    pub conflict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreferencesSnapshot {
    pub revision: String,
    pub entries: Vec<PreferenceEntry>,
    pub sync: crate::NativeSyncStatus,
    /// Fleet machine icons replicate between paired machines, independently of
    /// the settings-sync group: `group_id` is set once this machine is paired,
    /// and each peer reports its icon delivery. Absent from older servers.
    #[serde(default)]
    pub machine_icon_sync: crate::NativeSyncStatus,
    /// Desired state is durable but its Core projection still needs repair.
    pub pending: bool,
}
