//! Noli's source-control providers (GitHub and GitLab).
//!
//! Local Git tools run through [`Runner`] on the owning machine. Provider reads
//! use the explicit native transport and acting account; writes use the durable
//! mutation journal and payload-bound authorization. This crate never discovers
//! CLI credentials or falls back to a provider command.

mod avatar;
mod changes;
mod clone;
mod identity;
mod lookup;
pub mod origins;
mod remote;
mod runner;
mod settle;
pub mod transport;
pub mod resources;
pub mod forge_issues;
pub mod decomposition;
pub mod forge_ci;
pub mod issue_writes;
pub mod github_issue_fields;
#[cfg(test)]
mod github_issue_fields_tests;
pub mod issue_lifecycle;
pub mod work_items;
pub mod gitlab_issues;
pub mod issue_attachments;
pub mod boards;
pub mod metadata;
pub mod projects;
pub mod ci_actions;
pub mod ci_caches;
pub mod ci_schedules;
pub mod mutations;
pub mod write_tools;
pub mod reviews;
pub mod merge;
pub mod releases;
pub mod repository_content;
pub mod repository_discovery;
pub mod repository_admin;
pub mod release_storage;
pub mod distribution;
pub mod distribution_download;
pub mod artifact_registry;
pub mod registry_packages;
pub mod release_tags;
pub mod task_watchers;
pub mod review_watch;
pub mod ci_data;
pub mod artifact_cache;
pub mod variables;
pub mod attestations;
pub mod release_attestations;

pub use avatar::{gitlab_avatar_bytes, repository_avatar};
pub use changes::{
    ChangeKey, ChangeRef, RateLimits, Schedule, discover_changes, discover_changes_with_context, fetch_change, fetch_created_change,
    parse_change_reference, parse_time_ms, sort_changes,
};
pub use clone::{clone, clone_directory_name, parse_clone_progress};
pub use identity::{
    RemoteLocation, ReviewContext, classify_host, identity_for_remote, identity_from_url, mapped_identity, parse_remote_url, pick_remote,
    remote_identities, repository_identity_checked, review_context, review_context_for_remotes, review_context_for_target,
};
pub use lookup::{RepositoryLookup, lookup};
pub use remote::{Backoff, Fetcher, remote_status};
pub use runner::{Cmd, CmdOutput, LineSink, RunError, Runner, drain_lines};
pub use settle::{SettleInput, SettlePolicy, settle_decision};

/// Why a provider call failed. Text is for display and never holds a token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ForgeError {
    /// The request itself is wrong (bad repository path, missing host).
    #[error("{0}")]
    Input(String),
    /// Not signed in, or the token was rejected.
    #[error("{0}")]
    Auth(String),
    #[error("{0}")]
    PermissionDenied(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    MergeState(#[from] crate::merge::MergeState),
    #[error("{0}")]
    UnknownOutcome(String),
    #[error("{0}")]
    NotFound(String),
    /// A known timer is a lower bound, not permission to replay a mutation.
    /// None means admission depends on in-flight work or no deadline is known.
    #[error("{message}")]
    RateLimited { message: String, retry_after_ms: Option<u64> },
    #[error("{0}")]
    Cancelled(String),
    #[error("{0}")]
    Failed(String),
    /// A local prerequisite, such as fleet credential renewal, is temporarily
    /// unavailable. Nothing reached the provider; the same request may succeed later.
    #[error("{0}")]
    Unavailable(String),
}

impl ForgeError {
    /// Stable code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Input(_) => "forge_input",
            Self::Auth(_) => "forge_auth",
            Self::PermissionDenied(_) => "forge_permission_denied",
            Self::Unsupported(_) => "forge_unsupported",
            Self::Conflict(_) => "forge_conflict",
            Self::MergeState(state) => match state {
                crate::merge::MergeState::Merged => "forge_merge_already_merged",
                crate::merge::MergeState::Closed => "forge_merge_closed",
                crate::merge::MergeState::Draft => "forge_merge_draft",
                crate::merge::MergeState::Calculating => "forge_merge_calculating",
                crate::merge::MergeState::Unknown => "forge_merge_state_unknown",
            },
            Self::UnknownOutcome(_) => "forge_unknown_outcome",
            Self::NotFound(_) => "forge_not_found",
            Self::RateLimited { .. } => "forge_rate_limited",
            Self::Cancelled(_) => "cancelled",
            Self::Failed(_) => "forge_failed",
            Self::Unavailable(_) => "forge_unavailable",
        }
    }
}
