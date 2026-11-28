//! Repository administration is always an operation-bound human decision.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeRepositoryVisibility { Private, Internal, Public }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeRepositoryRole { Guest, Reporter, Developer, Maintainer, Owner, Read, Triage, Write, Maintain, Admin }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeRepositoryMirrorDirection { Pull, Push }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeRepositoryAdminWrite {
    Create {
        namespace: String, name: String, description: String, visibility: ForgeRepositoryVisibility,
        /// Generate from the selected repository's default branch rather than an empty repository.
        #[serde(default)]
        from_selected_template: bool,
    },
    Fork { namespace: String, name: String },
    Edit { description: String, visibility: ForgeRepositoryVisibility, default_branch: String },
    Rename { name: String },
    Archive,
    Unarchive,
    Delete,
    Transfer { namespace: String },
    /// GitHub requires a branch. GitLab pull-mirror synchronization uses None for all configured refs.
    Sync { branch: Option<String> },
    Mirror { direction: ForgeRepositoryMirrorDirection, url: String, enabled: bool, mirror_id: Option<String> },
    Membership { user: String, role: Option<ForgeRepositoryRole> },
    Autolink { id: Option<String>, key_prefix: String, url_template: String, alphanumeric: bool, remove: bool },
    /// GitLab's native equivalent of repository issue autolinks. The issues URL uses :id.
    IssueTracker { project_url: String, issues_url: String, new_issue_url: String, remove: bool },
    /// Publishes one skill document to an explicit branch and path, never an endpoint.
    CatalogPublication { git_ref: String, expected_head: String, path: String, content: String, message: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryAdminSnapshot {
    pub repository: crate::StableRepositoryId,
    pub path: String,
    pub description: String,
    pub visibility: ForgeRepositoryVisibility,
    pub default_branch: String,
    pub archived: bool,
    /// Bounded provider state relevant to this operation, captured by the account owner.
    pub operation_state: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeRepositoryAdminEvidence {
    pub operation_id: String,
    pub payload_digest: String,
    pub actor_id: String,
    pub observed_state: String,
    pub result: Option<crate::ForgeResourceHandle>,
}
impl ForgeRepositoryAdminWrite {
    pub fn validate(&self) -> Result<(), &'static str> {
        fn text(s: &str, max: usize) -> bool { !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control) }
        fn component(s: &str) -> bool { text(s, 255) && s != "." && s != ".." && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) }
        fn namespace(s: &str) -> bool { s.len() <= 1024 && s.split('/').all(component) }
        use ForgeRepositoryAdminWrite::*;
        let valid = match self {
            Create { namespace: ns, name, description, .. } => namespace(ns) && component(name) && description.len() <= 4096 && !description.contains('\0'),
            Fork { namespace: ns, name } => namespace(ns) && component(name),
            Edit { description, default_branch, .. } => description.len() <= 4096 && !description.contains('\0') && text(default_branch, 255),
            Rename { name } => component(name),
            Transfer { namespace: ns } => namespace(ns),
            Sync { branch } => branch.as_ref().is_none_or(|branch| text(branch, 255)),
            Mirror { url, mirror_id, .. } => text(url, 2048) && mirror_id.as_ref().is_none_or(|id| component(id)),
            Membership { user, .. } => component(user),
            Autolink { id, key_prefix, url_template, remove, .. } => id.as_ref().is_none_or(|id| component(id)) && if *remove { id.is_some() } else { text(key_prefix, 128) && text(url_template, 2048) && url_template.contains("<num>") },
            IssueTracker { project_url, issues_url, new_issue_url, remove } => *remove || (text(project_url,2048) && text(issues_url,2048) && issues_url.contains(":id") && text(new_issue_url,2048)),
            CatalogPublication { git_ref, expected_head, path, content, message } => text(git_ref, 255)
                && matches!(expected_head.len(), 40 | 64) && expected_head.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                && path.len() <= 1024 && !path.starts_with('/') && path.split('/').all(component) && (path == "SKILL.md" || path.ends_with("/SKILL.md"))
                && !content.trim().is_empty() && content.len() <= 128 * 1024 && !content.contains('\0') && text(message, 4096),
            Archive | Unarchive | Delete => true,
        };
        if valid { Ok(()) } else { Err("Repository administration requires bounded explicit names, paths and content.") }
    }
    pub fn matches_evidence(&self, identity: &crate::ForgeMutationIdentity, evidence: &ForgeRepositoryAdminEvidence) -> bool {
        evidence.operation_id == identity.operation_id && evidence.payload_digest == identity.payload_digest
            && evidence.actor_id == identity.actor.user_id && !evidence.observed_state.is_empty() && evidence.observed_state.len() <= 32768
            && evidence.result.as_ref().is_none_or(|handle| handle.origin == identity.target.origin && handle.account == identity.target.account
                && handle.repository.provider() == identity.target.repository.provider() && handle.kind == crate::ForgeResourceKind::Repository
                && (matches!(self,Self::Create {..}|Self::Fork {..}) || handle.same_resource(&identity.target)))
    }
}
