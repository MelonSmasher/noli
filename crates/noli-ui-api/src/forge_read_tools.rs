//! Native host read intents never accept a caller, session, owner, URL or credential.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeIssuesRequest, ForgeResourcesRequest, ForgeReviewsRequest, ForgeCiRequest,
    ForgeBoardsRequest, ForgeCiDataSelection, ForgeCiLogWindow};

pub const FORGE_READ_DEFAULT_BYTES: u32 = 16 * 1024;
pub const FORGE_READ_MAX_BYTES: u32 = 64 * 1024;
pub const FORGE_READ_MIN_BYTES: u32 = 1024;

fn default_budget() -> u32 { FORGE_READ_DEFAULT_BYTES }

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReadToolRequest {
    Read {
        read: ForgeReadToolIntent,
        #[serde(default = "default_budget")]
        byte_budget: u32,
    },
    Continue {
        cursor: String,
        #[serde(default = "default_budget")]
        byte_budget: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "resource", content = "request", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeReadToolIntent {
    Issues(ForgeIssuesRequest),
    WorkItems(crate::ForgeWorkItemsRead),
    Review(ForgeResourcesRequest),
    Reviews(ForgeReviewsRequest),
    Ci(ForgeCiRequest),
    CiActions(crate::ForgeCiActionsRequest),
    Boards(ForgeBoardsRequest),
    Metadata(crate::ForgeMetadataRequest),
    Projects(crate::ForgeProjectsRequest),
    Releases(crate::ForgeReleasesRequest),
    Variables(crate::ForgeVariablesRequest),
    RepositoryContent(crate::ForgeRepositoryContentRequest),
    RepositoryDiscovery(crate::ForgeRepositoryDiscoveryRequest),
    Attestations(crate::ForgeAttestationRead),
    Distribution(crate::ForgeDistributionRead),
    ReleaseFiles {},
    ReleaseDownload { tag: String, asset_id: String },
    ReleaseFile { ticket: String, offset: u64, length: u32 },
    TaskSnapshot { attempt_id: crate::TaskAttemptId, sequence: u64 },
    Watch { watch_id: String },
    Log { selection: ForgeCiDataSelection, window: ForgeCiLogWindow },
    Report { selection: ForgeCiDataSelection, artifact_id: Option<String> },
    Artifacts { selection: ForgeCiDataSelection },
    /// Retains a bounded archive privately and returns metadata plus an opaque ticket, never bytes.
    DownloadArtifact { selection: ForgeCiDataSelection, artifact_id: String },
    Caches(crate::ForgeCiCachesRequest),
}

/// A next read is a typed locator, never a reusable authority grant.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWatchReadResponse {
    pub target: crate::WatchTarget,
    pub next_read: Option<ForgeReadToolIntent>,
    pub until: Option<crate::WatchUntil>,
    pub outcome: Option<crate::WatchOutcome>,
    pub events: Vec<crate::WatchEvent>,
}

impl ForgeReadToolRequest {
    pub fn byte_budget(&self) -> Result<usize, &'static str> {
        let budget = match self { Self::Read { byte_budget, .. } | Self::Continue { byte_budget, .. } => *byte_budget };
        if !(FORGE_READ_MIN_BYTES..=FORGE_READ_MAX_BYTES).contains(&budget) {
            return Err("byte_budget must be between 1024 and 65536 bytes.");
        }
        if let Self::Continue { cursor, .. } = self
            && (cursor.len() != 36 || !cursor.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-')) {
            return Err("Use the opaque cursor returned by this native session.");
        }
        Ok(budget as usize)
    }

    pub fn model_parameters() -> Result<serde_json::Value, serde_json::Error> {
        let mut schema = schemars::schema_for!(Self);
        schema.insert("type".into(), serde_json::Value::String("object".into()));
        serde_json::to_value(schema)
    }
}

/// Concatenate content in offset order, then decode the resulting JSON document.
/// Splitting text rather than truncating DTO fields preserves handles, canonical links,
/// provider pagination, freshness, permission and unsupported-feature distinctions.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeReadToolPage {
    pub version: u32,
    pub trust: String,
    pub encoding: String,
    pub offset: usize,
    pub total_bytes: usize,
    pub content: String,
    pub next_cursor: Option<String>,
}
