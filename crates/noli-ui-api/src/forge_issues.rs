//! Issue browsing uses native identities and provider-specific filters.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeAccountPermission, ForgeCacheContext, ForgeCollectionSnapshot, ForgeFeatureSupport, ForgeReadOwner, ForgeRepositoryRef, ForgeResourceHandle, ForgeUser};

pub const FORGE_ISSUE_PAGE_SIZE: u32 = 50;
pub const FORGE_ISSUE_MAX_PAGES: u32 = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueQuery {
    Github { qualifiers: String },
    Gitlab { search: String, state: String, labels: Vec<String>, milestone: Option<String>, assignee_id: Option<String>, author_id: Option<String>, confidential: Option<bool>, order_by: String, sort: String },
}
impl ForgeIssueQuery {
    pub fn validate(&self) -> Result<(), &'static str> {
        let text = |s: &str| s.len() <= 2048 && !s.chars().any(char::is_control);
        match self {
            Self::Github { qualifiers } => if text(qualifiers) { Ok(()) } else { Err("qualifiers must contain at most 2048 characters without control characters.") },
            Self::Gitlab { search, state, labels, milestone, assignee_id, author_id, order_by, sort, .. } => {
                if !text(search) { return Err("search must contain at most 2048 characters without control characters."); }
                if !["opened", "closed", "all"].contains(&state.as_str()) { return Err("state must be opened, closed, or all."); }
                if labels.len() > 20 || !labels.iter().all(|s| text(s) && !s.contains(',')) { return Err("labels must contain at most 20 names without commas or control characters, each at most 2048 characters."); }
                if milestone.as_ref().is_some_and(|s| !text(s)) { return Err("milestone must contain at most 2048 characters without control characters."); }
                for (field, value) in [("assignee_id", assignee_id), ("author_id", author_id)] {
                    if value.as_ref().is_some_and(|s| s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit())) {
                        return Err(if field == "assignee_id" { "assignee_id must contain 1 to 20 decimal digits." } else { "author_id must contain 1 to 20 decimal digits." });
                    }
                }
                if !["created_at", "updated_at", "due_date", "title", "iid", "label_priority", "milestone_due", "popularity", "priority", "relative_position", "weight"].contains(&order_by.as_str()) { return Err("order_by must be created_at, updated_at, due_date, title, iid, label_priority, milestone_due, popularity, priority, relative_position, or weight."); }
                if !["asc", "desc"].contains(&sort.as_str()) { return Err("sort must be asc or desc."); }
                Ok(())
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedForgeIssueFilter { pub name: String, pub query: ForgeIssueQuery }

/// GitHub `open`/`closed` and GitLab `active`/`closed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeMilestoneState { Open, Closed }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueMilestone {
    pub id: String,
    pub title: String,
    pub state: ForgeMilestoneState,
    /// Calendar date `YYYY-MM-DD`: GitLab's `due_date`, or the date of GitHub's `due_on`.
    pub due_date: Option<String>,
}

/// Milestone list filter: open (GitLab `active`), closed, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeMilestoneFilter { Open, Closed, All }

/// Issue counts the provider reports on the milestone itself. GitHub's include pull requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMilestoneProgress { pub total: u32, pub closed: u32 }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeMilestoneSummary {
    pub milestone: ForgeIssueMilestone,
    /// `None` when the provider returns no statistics for this milestone.
    pub progress: Option<ForgeMilestoneProgress>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssue {
    pub handle: ForgeResourceHandle,
    pub title: String,
    pub body: Option<String>,
    pub state: String,
    pub author: Option<ForgeUser>,
    pub assignees: Vec<ForgeUser>,
    // GitLab issue responses expose label names, not label IDs. Do not invent handles.
    pub labels: Vec<String>,
    pub milestone: Option<ForgeIssueMilestone>,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub confidential: bool,
    pub issue_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssuePage<T> { pub items: Vec<T>, pub next_page: Option<u32>, pub truncated: bool }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeIssueMetadataKind { Labels, Milestones, Assignees }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueFilterOption { pub id: String, pub name: String, pub description: Option<String> }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeIssueRelationKind { Children, BlockedBy, Blocking, Related, Reviews }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeIssueTimelineStream { Discussion, Labels, Milestones, State }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueRelation { pub kind: ForgeIssueRelationKind, pub target: ForgeResourceHandle, pub title: String }

/// Commits have native SHA identity, not an invented numeric resource ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueCommitRef { pub repository: ForgeRepositoryRef, pub sha: String, pub web_url: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueTimelineEntry {
    pub id: String,
    pub event: String,
    pub body: Option<String>,
    pub author: Option<ForgeUser>,
    pub created_ms: i64,
    pub resource: Option<ForgeResourceHandle>,
    pub commit: Option<ForgeIssueCommitRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueRelations {
    pub support: ForgeFeatureSupport,
    /// Read visibility only. A successful relation read never grants write access.
    pub permission: ForgeAccountPermission,
    /// Provider evidence for editing this parent's hierarchy as the selected account.
    /// Unknown when the provider or deployment exposes no hierarchy-specific evidence.
    /// This is an affordance hint, not authorization for the final native mutation.
    #[serde(default = "unknown_hierarchy_write_permission")]
    pub write_permission: ForgeAccountPermission,
    pub page: ForgeIssuePage<ForgeIssueRelation>,
}

fn unknown_hierarchy_write_permission() -> ForgeAccountPermission {
    ForgeAccountPermission::Unknown { reason: "Hierarchy write permission was not supplied by this producer.".into() }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueRead {
    Incidents { read: crate::ForgeIncidentRead },
    GitlabFields { handle: ForgeResourceHandle },
    List { query: ForgeIssueQuery, page: u32 },
    Detail { handle: ForgeResourceHandle },
    Lifecycle { handle: ForgeResourceHandle },
    GithubMetadata { handle: ForgeResourceHandle },
    Timeline { handle: ForgeResourceHandle, stream: ForgeIssueTimelineStream, page: u32 },
    Metadata { kind: ForgeIssueMetadataKind, page: u32 },
    /// One page of repository milestones with native progress counts, soonest due first.
    Milestones { state: ForgeMilestoneFilter, page: u32 },
    Relations { handle: ForgeResourceHandle, kind: ForgeIssueRelationKind, page: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssuesRequest { pub read: ForgeIssueRead, pub offline: bool }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueData {
    Incidents(crate::ForgeIncidentData),
    GitlabFields(crate::ForgeGitlabIssueObservation),
    List(ForgeIssuePage<ForgeIssue>),
    Detail(ForgeIssue),
    Lifecycle(crate::ForgeIssueLifecycleSnapshot),
    GithubMetadata(crate::ForgeGithubIssueMetadata),
    Timeline(ForgeIssuePage<ForgeIssueTimelineEntry>),
    Metadata(ForgeIssuePage<ForgeIssueFilterOption>),
    Milestones(ForgeIssuePage<ForgeMilestoneSummary>),
    Relations(ForgeIssueRelations),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssuesResponse { pub owner: ForgeReadOwner, pub context: ForgeCacheContext, pub snapshot: ForgeCollectionSnapshot<ForgeIssueData> }

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn relation_reads_never_supply_a_missing_write_permission() {
        let mut value=serde_json::json!({"support":{"state":"supported"},"permission":{"state":"allowed"},"page":{"items":[],"next_page":null,"truncated":false}});
        let legacy:ForgeIssueRelations=serde_json::from_value(value.clone()).unwrap();
        assert_eq!(legacy.permission,ForgeAccountPermission::Allowed);
        assert!(matches!(legacy.write_permission,ForgeAccountPermission::Unknown {..}));
        for permission in [ForgeAccountPermission::Allowed,ForgeAccountPermission::Denied {reason:"Read-only account".into()},ForgeAccountPermission::Unknown {reason:"No provider evidence".into()}] {
            value["write_permission"]=serde_json::to_value(&permission).unwrap();
            let relations:ForgeIssueRelations=serde_json::from_value(value.clone()).unwrap();
            assert_eq!(relations.permission,ForgeAccountPermission::Allowed);
            assert_eq!(relations.write_permission,permission);
        }
    }
}
