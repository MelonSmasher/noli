//! Repository content is read only at immutable commit IDs, never an implicit default branch.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::ForgeCacheContext;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeRepositoryContentRead {
    ResolveRef { git_ref: String },
    Directory { commit_sha: String, path: String, page: u32 },
    File { commit_sha: String, path: String },
    History { commit_sha: String, path: Option<String>, page: u32 },
    Archive { commit_sha: String, format: ForgeRepositoryArchiveFormat },
    /// GitLab generates text without committing a changelog file.
    Changelog { from_sha: String, to_sha: String, version: String },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeRepositoryArchiveFormat { Zip, TarGz }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryContentRequest { pub read: ForgeRepositoryContentRead, pub offline: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeRepositoryEntryKind { File, Directory, Symlink, Submodule }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryEntry { pub path: String, pub object_sha: String, pub kind: ForgeRepositoryEntryKind, pub size: Option<u64> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryCommit {
    pub sha: String, pub parents: Vec<String>, pub message: String,
    pub author_name: String, pub authored_at: String, pub web_url: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeRepositoryContentValue {
    Ref { git_ref: String, commit_sha: String },
    Directory { commit_sha: String, path: String, items: Vec<ForgeRepositoryEntry>, next_page: Option<u32>, truncated: bool },
    File { commit_sha: String, path: String, object_sha: String, size: u64, encoding: String, content: String, sha256: String },
    History { commit_sha: String, path: Option<String>, items: Vec<ForgeRepositoryCommit>, next_page: Option<u32>, truncated: bool },
    Archive { commit_sha: String, format: ForgeRepositoryArchiveFormat, size: u64, encoding: String, content: String, sha256: String },
    Changelog { from_sha: String, to_sha: String, version: String, notes: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryContentData { pub context: ForgeCacheContext, pub value: ForgeRepositoryContentValue }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryContentResponse {
    pub owner: crate::ForgeReadOwner, pub context: ForgeCacheContext,
    pub snapshot: crate::ForgeCollectionSnapshot<ForgeRepositoryContentData>,
}
