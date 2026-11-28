//! PR/MR watch selection. The shared task watcher owns persistence and admission.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewWatchClass {
    Review,
    Comment,
    Checks,
    Conflict,
}
