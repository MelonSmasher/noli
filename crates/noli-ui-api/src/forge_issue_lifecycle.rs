//! Operation-scoped issue lifecycle intents. None is an offline draft or reusable grant.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeKind, ForgeMutationIdentity, ForgeResourceHandle, ForgeResourceKind, StableRepositoryId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueLifecycleMutation {
    Delete { confirmed: bool },
    /// GitHub only. GitLab has no native pinned-issue operation.
    Pin { pinned: bool },
    Transfer { repository: StableRepositoryId, confirmed: bool },
    /// Creates a new branch at an exact commit. GitLab requires the issue IID prefix.
    CreateDevelopmentBranch { name: String, oid: String },
    /// GitHub's native duplicate relationship, not a generic related-issue link.
    Duplicate { canonical: ForgeResourceHandle, marked: bool },
}
impl ForgeIssueLifecycleMutation {
    pub fn validate(&self) -> Result<(), &'static str> {
        let valid = match self {
            Self::Delete { confirmed } | Self::Transfer { confirmed, .. } => *confirmed,
            Self::Pin { .. } | Self::Duplicate { .. } => true,
            Self::CreateDevelopmentBranch { name, oid } => {
                !name.is_empty() && name.len() <= 255 && !name.starts_with(['-', '/']) && !name.ends_with(['.', '/'])
                    && !name.contains("..") && !name.contains("@{") && !name.contains("//") && name != "@"
                    && name.split('/').all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
                    && !name.chars().any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
                    && matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            },
        };
        if valid { Ok(()) } else { Err("Lifecycle change requires explicit destructive confirmation or a valid branch and exact commit.") }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueLifecycleEvidence {
    Deleted { target: ForgeResourceHandle },
    Pinned { pinned: bool },
    Transferred { result: ForgeResourceHandle },
    DevelopmentBranch { name: String, oid: String },
    Duplicate { canonical: ForgeResourceHandle, marked: bool },
}
impl ForgeIssueLifecycleEvidence {
    pub fn matches(&self, operation: &ForgeIssueLifecycleMutation, identity: &ForgeMutationIdentity) -> bool {
        use ForgeIssueLifecycleMutation as M;
        match (operation, self) {
            (M::Delete { confirmed: true }, Self::Deleted { target }) => target.same_resource(&identity.target),
            (M::Pin { pinned }, Self::Pinned { pinned: actual }) => identity.target.repository.provider() == ForgeKind::Github && pinned == actual,
            (M::Transfer { repository, confirmed: true }, Self::Transferred { result }) => {
                let context = ForgeCacheContext { repository: crate::ForgeRepositoryRef { origin: identity.context.repository.origin.clone(), id: repository.clone() }, ..identity.context.clone() };
                let same_github_issue = match (&identity.target.resource, &result.resource) {
                    (crate::ForgeResourceId::Github { id, node_id, .. }, crate::ForgeResourceId::Github { id: actual, node_id: actual_node, .. }) => id == actual && node_id == actual_node,
                    (crate::ForgeResourceId::Gitlab { .. }, crate::ForgeResourceId::Gitlab { .. }) => true,
                    _ => false,
                };
                result.kind == ForgeResourceKind::Issue && result.validate_for(&context).is_ok() && same_github_issue
                    && repository != &identity.target.repository && repository.provider() == identity.target.repository.provider()
            },
            (M::CreateDevelopmentBranch { name, oid }, Self::DevelopmentBranch { name: actual, oid: actual_oid }) => name == actual && oid == actual_oid,
            (M::Duplicate { canonical, marked }, Self::Duplicate { canonical: actual, marked: actual_marked }) => canonical.same_resource(actual) && marked == actual_marked && identity.target.repository.provider() == ForgeKind::Github,
            _ => false,
        }
    }
}
