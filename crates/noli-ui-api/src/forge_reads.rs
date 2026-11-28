//! Native read ownership. Expected account IDs never grant repository access.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeAccountId, ForgeFreshness, ForgeRepositoryRef, ForgeValidators};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReadOwner {
    Thread { thread_id: String },
    Repository { repository: ForgeRepositoryRef, account: ForgeAccountId },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCollectionSnapshot<T> {
    pub data: T,
    pub fetched_ms: i64,
    pub freshness: ForgeFreshness,
    pub validators: ForgeValidators,
}
