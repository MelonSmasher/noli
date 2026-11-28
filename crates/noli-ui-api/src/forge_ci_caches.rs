//! Native cache objects are repository/account scoped, not pipeline artifacts.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::ForgeResourceHandle;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCiCache {
    pub repository: ForgeResourceHandle,
    pub id: String,
    pub key: String,
    pub git_ref: String,
    pub version: String,
    pub created_at: String,
    pub size_in_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiCachesRequest {
    /// One page, at most 50 items. Page numbers are bounded to 20.
    List { page: u32, key: Option<String>, git_ref: Option<String> },
    /// GitHub has no GET-by-ID cache API. Resolve an exact selection through a
    /// bounded filtered collection; incomplete results cannot establish detail.
    Detail { cache: ForgeCiCache },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeCiCachesResponse {
    List { repository: ForgeResourceHandle, caches: Vec<ForgeCiCache>, total_count: u64, next_page: Option<u32>, incomplete: bool },
    Detail { cache: ForgeCiCache },
}
