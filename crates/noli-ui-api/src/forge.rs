//! Native forge deployment and repository identities. These contain no credentials.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ForgeKind;

/// Canonical credential-free web deployment base, independent of Git transport.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ForgeOriginId(pub String);

/// Opaque durable account identity, never inferred from a login name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ForgeAccountId(pub String);

/// Content-addressed trust policy identity, not a machine-local certificate path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ForgeCaPolicyRef(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForgeOrigin {
    pub id: ForgeOriginId,
    pub provider: ForgeKind,
    pub web_base: String,
    pub rest_base: String,
    pub graphql_base: Option<String>,
    /// Human-configured GitLab Artifact Registry npm endpoint, never a tool-supplied URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_registry_base: Option<String>,
    pub ca_policy: Option<ForgeCaPolicyRef>,
    /// Changes whenever API endpoints or trust policy change.
    pub revision: u64,
}

/// Provider numeric IDs are strings to preserve their precision in JavaScript.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum StableRepositoryId {
    Github { repository_id: String, node_id: String },
    Gitlab { project_id: String },
}

impl StableRepositoryId {
    pub fn provider(&self) -> ForgeKind {
        match self {
            Self::Github { .. } => ForgeKind::Github,
            Self::Gitlab { .. } => ForgeKind::Gitlab,
        }
    }

    pub fn provider_id(&self) -> &str {
        match self {
            Self::Github { repository_id, .. } => repository_id,
            Self::Gitlab { project_id } => project_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryRef {
    pub origin: ForgeOriginId,
    pub id: StableRepositoryId,
}

impl crate::RepositoryIdentity {
    /// Native requests cannot use a mutable locator as repository identity.
    pub fn repository_ref(&self) -> Option<ForgeRepositoryRef> {
        let id = self.stable.as_ref()?;
        if self.forge != Some(id.provider()) { return None; }
        Some(ForgeRepositoryRef { origin: self.origin.clone()?, id: id.clone() })
    }

    /// Transport spellings and historical preference keys do not identify a native repository.
    pub fn same_repository(&self, other: &Self) -> bool {
        if self.forge != other.forge { return false; }
        match (&self.origin, &other.origin) {
            (Some(left), Some(right)) => left == right && match (&self.stable, &other.stable) {
                (Some(left), Some(right)) => left == right,
                _ => self.path.eq_ignore_ascii_case(&other.path),
            },
            _ => self.key == other.key,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ForgeRepository {
    pub repository: ForgeRepositoryRef,
    pub path: String,
    pub web_url: String,
    pub default_branch: Option<String>,
    /// A separate repository, never an implicit review target.
    pub upstream: Option<ForgeRepositoryRef>,
    pub fetched_ms: i64,
}

// Observation age is not a repository change and must not invalidate dialogs.
impl PartialEq for ForgeRepository {
    fn eq(&self, other: &Self) -> bool {
        self.repository == other.repository
            && self.path == other.path
            && self.web_url == other.web_url
            && self.default_branch == other.default_branch
            && self.upstream == other.upstream
    }
}
impl Eq for ForgeRepository {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ForgeCapabilityState {
    Supported,
    Unsupported { reason: String },
    Unknown { reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ForgeOriginProbe {
    pub origin: ForgeOriginId,
    pub checked_ms: i64,
    pub version: Option<String>,
    pub api_version: Option<String>,
    pub capabilities: BTreeMap<String, ForgeCapabilityState>,
    pub limitations: Vec<String>,
}

impl PartialEq for ForgeOriginProbe {
    fn eq(&self, other: &Self) -> bool {
        self.origin == other.origin
            && self.version == other.version
            && self.api_version == other.api_version
            && self.capabilities == other.capabilities
            && self.limitations == other.limitations
    }
}
impl Eq for ForgeOriginProbe {}
