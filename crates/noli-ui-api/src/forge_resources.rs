//! Provider-native resources. URLs are destinations, never authorization inputs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeAccountId, ForgeCaPolicyRef, ForgeOriginId, ForgeRepositoryRef, StableRepositoryId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeResourceKind {
    Repository, Issue, Comment, Review, ReviewThread, Pipeline, Job, Release, Tag,
    Milestone, Label, ProjectItem, WorkItem,
}

/// Numeric provider IDs and numbers are decimal strings, not JavaScript numbers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeResourceId {
    Github { id: String, node_id: Option<String>, number: Option<String> },
    Gitlab { id: String, number: Option<String> },
    GithubNode { node_id: String },
    GitlabDiscussion { discussion_id: String },
    GitlabRelease { tag_name: String },
    /// GitLab boards expose issues in lists, not a fabricated project-item ID.
    GitlabBoardItem { board_id: String, issue_id: String },
    /// Tags have a native ref name rather than a numeric resource ID.
    GithubTag { name: String },
    GitlabTag { name: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeResourceHandle {
    pub origin: ForgeOriginId,
    pub account: ForgeAccountId,
    pub repository: StableRepositoryId,
    pub kind: ForgeResourceKind,
    pub resource: ForgeResourceId,
    pub web_url: String,
}

impl ForgeResourceHandle {
    pub fn repository_ref(&self) -> ForgeRepositoryRef {
        ForgeRepositoryRef { origin: self.origin.clone(), id: self.repository.clone() }
    }
    /// Excludes mutable paths and display numbers. Renaming a repository does not change identity.
    /// When both handles know a GitHub node ID, it must agree with the numeric identity.
    pub fn same_resource(&self, other: &Self) -> bool {
        self.origin == other.origin && self.account == other.account
            && self.repository == other.repository && self.kind == other.kind
            && match (&self.resource, &other.resource) {
                (ForgeResourceId::Github { id: a, node_id: an, .. }, ForgeResourceId::Github { id: b, node_id: bn, .. }) =>
                    a == b && match (an, bn) { (Some(a), Some(b)) => a == b, _ => true },
                (ForgeResourceId::Gitlab { id: a, .. }, ForgeResourceId::Gitlab { id: b, .. }) => a == b,
                (ForgeResourceId::GithubTag { name: a }, ForgeResourceId::GithubTag { name: b })
                | (ForgeResourceId::GitlabTag { name: a }, ForgeResourceId::GitlabTag { name: b }) => a == b,
                (ForgeResourceId::GithubNode { node_id: a }, ForgeResourceId::GithubNode { node_id: b }) => a == b,
                (ForgeResourceId::GitlabDiscussion { discussion_id: a }, ForgeResourceId::GitlabDiscussion { discussion_id: b }) => a == b,
                (ForgeResourceId::GitlabRelease { tag_name: a }, ForgeResourceId::GitlabRelease { tag_name: b }) => a == b,
                (ForgeResourceId::GitlabBoardItem { board_id: a, issue_id: ai }, ForgeResourceId::GitlabBoardItem { board_id: b, issue_id: bi }) => a == b && ai == bi,
                _ => false,
            }
    }
}

/// Exact authorization and representation partition. No validator crosses this boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeCacheContext {
    pub repository: ForgeRepositoryRef,
    pub account: ForgeAccountId,
    pub authorization_generation: u64,
    pub binding_generation: Option<u64>,
    pub origin_revision: u64,
    pub ca_policy: Option<ForgeCaPolicyRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeValidators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeFreshness {
    /// Confirmed by a response for this exact actor and context.
    Fresh { checked_ms: i64 },
    Stale { checked_ms: i64, reason: ForgeStaleReason },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeStaleReason { Offline, NotRevalidated }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeResourceSnapshot {
    pub resource: ForgeResource,
    /// Time the body was fetched. A 304 never changes this timestamp.
    pub fetched_ms: i64,
    pub freshness: ForgeFreshness,
    pub validators: ForgeValidators,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeUser { pub id: String, pub login: String, pub display_name: Option<String> }

/// Native extensions are typed, never an unstructured JSON preservation bag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "provider", content = "data", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeExtension<G, L> { Github(G), Gitlab(L) }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryResource {
    pub path: String, pub description: Option<String>, pub default_branch: Option<String>,
    pub private: bool, pub archived: bool,
    pub extension: ForgeExtension<GithubRepository, GitlabRepository>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubRepository { pub node_id: String, pub is_fork: bool, pub parent: Option<ForgeRepositoryRef>, pub visibility: String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabRepository { pub namespace_id: String, pub visibility: String, pub forked_from: Option<ForgeRepositoryRef>, pub merge_requests_enabled: bool }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueResource {
    pub title: String, pub body: Option<String>, pub author: Option<ForgeUser>, pub assignees: Vec<ForgeUser>,
    pub labels: Vec<ForgeResourceHandle>, pub milestone: Option<ForgeResourceHandle>,
    pub created_ms: i64, pub updated_ms: i64,
    pub extension: ForgeExtension<GithubIssue, GitlabIssue>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubIssue { pub state: GithubIssueState, pub state_reason: Option<GithubIssueStateReason>, pub locked: bool, pub node_id: String }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubIssueState { Open, Closed }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubIssueStateReason { Completed, NotPlanned, Reopened, Duplicate }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabIssue { pub state: GitlabIssueState, pub confidential: bool, pub discussion_locked: bool, pub issue_type: String, pub weight: Option<u32>, pub due_date: Option<String> }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitlabIssueState { Opened, Closed }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommentResource { pub parent: ForgeResourceHandle, pub body: String, pub author: ForgeUser, pub created_ms: i64, pub updated_ms: i64, pub extension: ForgeExtension<GithubComment, GitlabComment> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubComment { pub node_id: String, pub author_association: String, pub minimized_reason: Option<String> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabComment { pub system: bool, pub internal: bool, pub noteable_type: String, pub discussion_id: Option<String>, pub resolvable: bool, pub resolved: Option<bool> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewResource { pub title: String, pub body: Option<String>, pub author: Option<ForgeUser>, pub head_repository: Option<ForgeRepositoryRef>, pub head_ref: String, pub head_sha: Option<String>, pub target_ref: String, pub draft: bool, pub created_ms: i64, pub updated_ms: i64, pub extension: ForgeExtension<GithubReview, GitlabReview> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubReview { pub node_id: String, pub state: GithubReviewState, pub merged: bool, pub merge_commit_sha: Option<String>, pub mergeable: Option<bool>, pub review_decision: Option<String>, pub auto_merge: Option<GithubAutoMerge>, pub merged_ms: Option<i64>, pub closed_ms: Option<i64> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubAutoMerge { pub enabled_by: ForgeUser, pub merge_method: GithubMergeMethod, pub commit_title: String, pub commit_message: String }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubMergeMethod { Merge, Squash, Rebase }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubReviewState { Open, Closed }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabReview { pub state: GitlabReviewState, pub detailed_merge_status: String, pub merge_commit_sha: Option<String>, pub squash_commit_sha: Option<String>, pub blocking_discussions_resolved: bool, pub remove_source_branch: Option<bool>, pub merge_when_pipeline_succeeds: bool, pub merged_ms: Option<i64>, pub closed_ms: Option<i64> }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitlabReviewState { Opened, Closed, Merged, Locked }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewThreadResource { pub review: ForgeResourceHandle, pub comments: Vec<ForgeResourceHandle>, pub extension: ForgeExtension<GithubReviewThread, GitlabReviewThread> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubReviewThread { pub node_id: String, pub resolved: bool, pub outdated: bool, pub path: String, pub line: Option<u32>, pub start_line: Option<u32>, pub diff_side: GithubDiffSide }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubDiffSide { Left, Right }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabReviewThread { pub discussion_id: String, pub individual_note: bool, pub resolvable: bool, pub resolved: bool, pub position: Option<GitlabDiffPosition> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabDiffPosition { pub base_sha: String, pub start_sha: String, pub head_sha: String, pub old_path: String, pub new_path: String, pub old_line: Option<u32>, pub new_line: Option<u32>, pub position_type: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PipelineResource { pub name: Option<String>, pub sha: String, pub git_ref: String, pub created_ms: i64, pub updated_ms: i64, pub extension: ForgeExtension<GithubRun, GitlabPipeline> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubRun { pub workflow_id: String, pub run_number: String, pub run_attempt: u32, pub event: String, pub status: GithubRunStatus, pub conclusion: Option<GithubConclusion>, pub head_branch: Option<String>, pub check_suite_id: Option<String> }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubRunStatus { Queued, InProgress, Completed, Waiting, Requested, Pending }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubConclusion { Success, Failure, Neutral, Cancelled, Skipped, TimedOut, ActionRequired, Stale, StartupFailure }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabPipeline { pub status: GitlabJobStatus, pub source: String, pub parent: Option<ForgeResourceHandle>, pub downstream: Vec<ForgeResourceHandle>, pub before_sha: Option<String>, pub yaml_errors: Option<String> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobResource { pub pipeline: ForgeResourceHandle, pub name: String, pub started_ms: Option<i64>, pub finished_ms: Option<i64>, pub extension: ForgeExtension<GithubJob, GitlabJob> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubJob { pub run_attempt: u32, pub status: GithubRunStatus, pub conclusion: Option<GithubConclusion>, pub runner_id: Option<String>, pub steps: Vec<GithubStep> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubStep { pub number: u32, pub name: String, pub status: GithubRunStatus, pub conclusion: Option<GithubConclusion>, pub started_ms: Option<i64>, pub completed_ms: Option<i64> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabJob { pub status: GitlabJobStatus, pub stage: String, pub allow_failure: bool, pub retried: bool, pub runner_id: Option<String>, pub failure_reason: Option<String>, pub environment: Option<String>, pub artifacts_expire_ms: Option<i64> }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitlabJobStatus { Created, WaitingForResource, Preparing, WaitingForCallback, Pending, Running, Success, Failed, Canceling, Canceled, Skipped, Manual, Scheduled }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseResource { pub tag_name: String, pub name: Option<String>, pub body: Option<String>, pub created_ms: i64, pub published_ms: Option<i64>, pub assets: Vec<ReleaseAsset>, pub extension: ForgeExtension<GithubRelease, GitlabRelease> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseAsset { pub id: String, pub name: String, pub size: u64, pub content_type: Option<String>, pub download_url: String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubRelease { pub draft: bool, pub prerelease: bool, pub target_commitish: String, pub immutable: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabRelease { pub upcoming: bool, pub historical: bool, pub commit_sha: String, pub milestones: Vec<ForgeResourceHandle>, pub evidence_sha: Option<String> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TagResource { pub name: String, pub target_sha: String, pub extension: ForgeExtension<GithubTag, GitlabTag> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubTag { pub annotated_object_sha: Option<String>, pub message: Option<String>, pub verification: Option<GithubTagVerification> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubTagVerification { pub verified: bool, pub reason: String, pub signature: Option<String>, pub payload: Option<String> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabTag { pub protected: bool, pub message: Option<String>, pub created_ms: Option<i64>, pub release: Option<ForgeResourceHandle> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MilestoneResource { pub title: String, pub description: String, pub due_date: Option<String>, pub extension: ForgeExtension<GithubMilestone, GitlabMilestone> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubMilestone { pub state: GithubIssueState, pub number: String, pub node_id: String, pub open_issues: u32, pub closed_issues: u32 }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabMilestone { pub state: GitlabMilestoneState, pub start_date: Option<String>, pub group_id: Option<String>, pub project_id: Option<String>, pub iid: String }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitlabMilestoneState { Active, Closed }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LabelResource { pub name: String, pub description: Option<String>, pub color: String, pub extension: ForgeExtension<GithubLabel, GitlabLabel> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubLabel { pub node_id: String, pub default: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabLabel { pub text_color: String, pub priority: Option<u32>, pub is_project_label: bool, pub archived: bool }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectItemResource { pub content: Option<ForgeResourceHandle>, pub extension: ForgeExtension<GithubProjectItem, GitlabBoardItem> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubProjectItem { pub project_node_id: String, pub item_node_id: String, pub archived: bool, pub draft_title: Option<String>, pub fields: Vec<GithubProjectFieldValue> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum GithubProjectFieldValue {
    Text { field_id: String, value: String }, Number { field_id: String, value: String },
    Date { field_id: String, value: String }, SingleSelect { field_id: String, option_id: String, name: String },
    Iteration { field_id: String, iteration_id: String, title: String, start_date: String, duration_days: u32 },
    Users { field_id: String, users: Vec<ForgeUser> }, Labels { field_id: String, labels: Vec<ForgeResourceHandle> },
    Milestone { field_id: String, milestone: Option<ForgeResourceHandle> },
    Repository { field_id: String, repository: ForgeRepositoryRef },
    Reviews { field_id: String, reviews: Vec<ForgeResourceHandle> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitlabBoardItem { pub board_id: String, pub list: GitlabBoardList, pub relative_position: Option<String> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitlabBoardList {
    Backlog { id: String }, Closed { id: String }, Label { id: String, label: ForgeResourceHandle },
    Assignee { id: String, user: ForgeUser }, Milestone { id: String, milestone: ForgeResourceHandle },
    Iteration { id: String, iteration_id: String, title: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeResourceData {
    Repository(RepositoryResource), Issue(IssueResource), Comment(CommentResource), Review(ReviewResource),
    ReviewThread(ReviewThreadResource), Pipeline(PipelineResource), Job(JobResource), Release(ReleaseResource),
    Tag(TagResource), Milestone(MilestoneResource), Label(LabelResource), ProjectItem(ProjectItemResource),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeResource { pub handle: ForgeResourceHandle, pub data: ForgeResourceData }

impl ForgeResource {
    pub fn validate_payload_identity(&self) -> Result<(), &'static str> {
        if self.data.kind() != self.handle.kind || self.data.provider() != self.handle.repository.provider() {
            return Err("resource body kind/provider does not match its handle");
        }
        let is_kind = |h: &ForgeResourceHandle, kind| h.kind == kind;
        let relations_match = match &self.data {
            ForgeResourceData::Issue(v) => v.labels.iter().all(|h| is_kind(h, ForgeResourceKind::Label))
                && v.milestone.as_ref().is_none_or(|h| is_kind(h, ForgeResourceKind::Milestone)),
            ForgeResourceData::Comment(v) => matches!(v.parent.kind, ForgeResourceKind::Issue | ForgeResourceKind::Review | ForgeResourceKind::ReviewThread),
            ForgeResourceData::ReviewThread(v) => is_kind(&v.review, ForgeResourceKind::Review)
                && v.comments.iter().all(|h| is_kind(h, ForgeResourceKind::Comment)),
            ForgeResourceData::Pipeline(v) => match &v.extension {
                ForgeExtension::Gitlab(v) => v.parent.as_ref().is_none_or(|h| is_kind(h, ForgeResourceKind::Pipeline))
                    && v.downstream.iter().all(|h| is_kind(h, ForgeResourceKind::Pipeline)),
                ForgeExtension::Github(_) => true,
            },
            ForgeResourceData::Job(v) => is_kind(&v.pipeline, ForgeResourceKind::Pipeline),
            ForgeResourceData::Release(v) => match &v.extension {
                ForgeExtension::Gitlab(v) => v.milestones.iter().all(|h| is_kind(h, ForgeResourceKind::Milestone)),
                ForgeExtension::Github(_) => true,
            },
            ForgeResourceData::Tag(v) => match &v.extension {
                ForgeExtension::Gitlab(v) => v.release.as_ref().is_none_or(|h| is_kind(h, ForgeResourceKind::Release)),
                ForgeExtension::Github(_) => true,
            },
            ForgeResourceData::ProjectItem(v) => v.content.as_ref().is_none_or(|h| matches!(h.kind, ForgeResourceKind::Issue | ForgeResourceKind::Review))
                && match &v.extension {
                    ForgeExtension::Github(v) => v.fields.iter().all(|field| match field {
                        GithubProjectFieldValue::Labels { labels, .. } => labels.iter().all(|h| is_kind(h, ForgeResourceKind::Label)),
                        GithubProjectFieldValue::Milestone { milestone, .. } => milestone.as_ref().is_none_or(|h| is_kind(h, ForgeResourceKind::Milestone)),
                        GithubProjectFieldValue::Reviews { reviews, .. } => reviews.iter().all(|h| is_kind(h, ForgeResourceKind::Review)),
                        _ => true,
                    }),
                    ForgeExtension::Gitlab(v) => match &v.list {
                        GitlabBoardList::Label { label, .. } => is_kind(label, ForgeResourceKind::Label),
                        GitlabBoardList::Milestone { milestone, .. } => is_kind(milestone, ForgeResourceKind::Milestone),
                        _ => true,
                    },
                },
            ForgeResourceData::Repository(_) | ForgeResourceData::Review(_) | ForgeResourceData::Milestone(_) | ForgeResourceData::Label(_) => true,
        };
        if !relations_match { return Err("native relationship role does not match the related resource kind"); }
        let node_matches = |node: &str| match &self.handle.resource {
            ForgeResourceId::Github { node_id: Some(id), .. } | ForgeResourceId::GithubNode { node_id: id } => id == node,
            ForgeResourceId::Github { node_id: None, .. } => true,
            _ => false,
        };
        let numbered = match &self.handle.resource {
            ForgeResourceId::Github { number, .. } | ForgeResourceId::Gitlab { number, .. } => number.is_some(),
            _ => false,
        };
        let valid = match &self.data {
            ForgeResourceData::Repository(v) => match (&v.extension, &self.handle.repository) {
                (ForgeExtension::Github(v), StableRepositoryId::Github { node_id, .. }) => node_id == &v.node_id && node_matches(&v.node_id),
                (ForgeExtension::Gitlab(_), StableRepositoryId::Gitlab { .. }) => true,
                _ => false,
            },
            ForgeResourceData::Issue(v) => numbered && match &v.extension { ForgeExtension::Github(v) => node_matches(&v.node_id), ForgeExtension::Gitlab(_) => true },
            ForgeResourceData::Comment(v) => match &v.extension { ForgeExtension::Github(v) => node_matches(&v.node_id), ForgeExtension::Gitlab(_) => true },
            ForgeResourceData::Review(v) => numbered && match &v.extension { ForgeExtension::Github(v) => node_matches(&v.node_id), ForgeExtension::Gitlab(_) => true },
            ForgeResourceData::ReviewThread(v) => match (&v.extension, &self.handle.resource) {
                (ForgeExtension::Github(v), ForgeResourceId::GithubNode { node_id }) => node_id == &v.node_id,
                (ForgeExtension::Gitlab(v), ForgeResourceId::GitlabDiscussion { discussion_id }) => discussion_id == &v.discussion_id,
                _ => false,
            },
            ForgeResourceData::Tag(v) => match &self.handle.resource { ForgeResourceId::GithubTag { name } | ForgeResourceId::GitlabTag { name } => name == &v.name, _ => false },
            ForgeResourceData::Release(v) => match &self.handle.resource { ForgeResourceId::GitlabRelease { tag_name } => tag_name == &v.tag_name, ForgeResourceId::Github { .. } => true, _ => false },
            ForgeResourceData::Milestone(v) => match (&v.extension, &self.handle.resource) {
                (ForgeExtension::Github(v), ForgeResourceId::Github { number: Some(number), .. }) => number == &v.number && node_matches(&v.node_id),
                (ForgeExtension::Gitlab(v), ForgeResourceId::Gitlab { number: Some(number), .. }) => number == &v.iid,
                _ => false,
            },
            ForgeResourceData::Label(v) => match &v.extension { ForgeExtension::Github(v) => node_matches(&v.node_id), ForgeExtension::Gitlab(_) => true },
            ForgeResourceData::ProjectItem(v) => match (&v.extension, &self.handle.resource) {
                (ForgeExtension::Github(v), ForgeResourceId::GithubNode { node_id }) => node_id == &v.item_node_id,
                (ForgeExtension::Gitlab(board), ForgeResourceId::GitlabBoardItem { board_id, issue_id }) => board_id == &board.board_id
                    && v.content.as_ref().is_some_and(|h| h.kind == ForgeResourceKind::Issue
                        && matches!(&h.resource, ForgeResourceId::Gitlab { id, .. } if id == issue_id)),
                _ => false,
            },
            ForgeResourceData::Pipeline(_) | ForgeResourceData::Job(_) => true,
        };
        if valid { Ok(()) } else { Err("native payload identity does not match its resource handle") }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeResourceFeature { GithubProjectFields, GithubDraftRelease, GitlabBoardLists, GitlabConfidentialIssue, Read }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeFeatureSupport { Supported, Unsupported { reason: String }, Unknown { reason: String } }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeAccountPermission { Allowed, Denied { reason: String }, Unknown { reason: String } }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeResourceAccess { pub feature: ForgeResourceFeature, pub support: ForgeFeatureSupport, pub permission: ForgeAccountPermission }

impl ForgeResourceData {
    pub fn kind(&self) -> ForgeResourceKind {
        match self {
            Self::Repository(_) => ForgeResourceKind::Repository, Self::Issue(_) => ForgeResourceKind::Issue,
            Self::Comment(_) => ForgeResourceKind::Comment, Self::Review(_) => ForgeResourceKind::Review,
            Self::ReviewThread(_) => ForgeResourceKind::ReviewThread, Self::Pipeline(_) => ForgeResourceKind::Pipeline,
            Self::Job(_) => ForgeResourceKind::Job, Self::Release(_) => ForgeResourceKind::Release,
            Self::Tag(_) => ForgeResourceKind::Tag, Self::Milestone(_) => ForgeResourceKind::Milestone,
            Self::Label(_) => ForgeResourceKind::Label, Self::ProjectItem(_) => ForgeResourceKind::ProjectItem,
        }
    }
    pub fn provider(&self) -> crate::ForgeKind {
        macro_rules! provider {
            ($value:expr) => { match &$value.extension {
                ForgeExtension::Github(_) => crate::ForgeKind::Github,
                ForgeExtension::Gitlab(_) => crate::ForgeKind::Gitlab,
            } };
        }
        match self {
            Self::Repository(v) => provider!(v), Self::Issue(v) => provider!(v), Self::Comment(v) => provider!(v),
            Self::Review(v) => provider!(v), Self::ReviewThread(v) => provider!(v), Self::Pipeline(v) => provider!(v),
            Self::Job(v) => provider!(v), Self::Release(v) => provider!(v), Self::Tag(v) => provider!(v),
            Self::Milestone(v) => provider!(v), Self::Label(v) => provider!(v), Self::ProjectItem(v) => provider!(v),
        }
    }
    /// Validate linked metadata without granting access to any linked repository.
    pub fn try_for_each_relation<E>(
        &self,
        mut handle: impl FnMut(&ForgeResourceHandle) -> Result<(), E>,
        mut repository: impl FnMut(&ForgeRepositoryRef) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Self::Repository(v) => match &v.extension {
                ForgeExtension::Github(v) => { if let Some(r) = &v.parent { repository(r)?; } },
                ForgeExtension::Gitlab(v) => { if let Some(r) = &v.forked_from { repository(r)?; } },
            },
            Self::Issue(v) => { for h in &v.labels { handle(h)?; } if let Some(h) = &v.milestone { handle(h)?; } },
            Self::Comment(v) => handle(&v.parent)?,
            Self::Review(v) => { if let Some(r) = &v.head_repository { repository(r)?; } },
            Self::ReviewThread(v) => { handle(&v.review)?; for h in &v.comments { handle(h)?; } },
            Self::Pipeline(v) => if let ForgeExtension::Gitlab(v) = &v.extension {
                if let Some(h) = &v.parent { handle(h)?; } for h in &v.downstream { handle(h)?; }
            },
            Self::Job(v) => handle(&v.pipeline)?,
            Self::Release(v) => if let ForgeExtension::Gitlab(v) = &v.extension { for h in &v.milestones { handle(h)?; } },
            Self::Tag(v) => if let ForgeExtension::Gitlab(v) = &v.extension { if let Some(h) = &v.release { handle(h)?; } },
            Self::ProjectItem(v) => {
                if let Some(h) = &v.content { handle(h)?; }
                match &v.extension {
                    ForgeExtension::Github(v) => for field in &v.fields { match field {
                        GithubProjectFieldValue::Labels { labels, .. } => { for h in labels { handle(h)?; } },
                        GithubProjectFieldValue::Milestone { milestone: Some(h), .. } => handle(h)?,
                        GithubProjectFieldValue::Repository { repository: r, .. } => repository(r)?,
                        GithubProjectFieldValue::Reviews { reviews, .. } => { for h in reviews { handle(h)?; } },
                        _ => {},
                    } },
                    ForgeExtension::Gitlab(v) => match &v.list {
                        GitlabBoardList::Label { label, .. } => handle(label)?,
                        GitlabBoardList::Milestone { milestone, .. } => handle(milestone)?,
                        _ => {},
                    },
                }
            },
            Self::Milestone(_) | Self::Label(_) => {},
        }
        Ok(())
    }
}

fn positive_decimal(value: &str) -> bool {
    !value.is_empty() && value.len() <= 40 && value.bytes().all(|b| b.is_ascii_digit())
        && (value.len() == 1 || !value.starts_with('0')) && value != "0"
}
fn opaque_id(value: &str) -> bool { !value.is_empty() && value.len() <= 2048 && !value.chars().any(char::is_control) }
fn stable_identity(id: &StableRepositoryId) -> bool {
    match id {
        StableRepositoryId::Github { repository_id, node_id } => positive_decimal(repository_id) && opaque_id(node_id),
        StableRepositoryId::Gitlab { project_id } => positive_decimal(project_id),
    }
}

impl ForgeResourceHandle {
    /// The same validator is used by the protocol, native adapter and disposable cache.
    pub fn validate_for(&self, context: &ForgeCacheContext) -> Result<(), &'static str> {
        self.validate_in_repository(context, &context.repository.id)
    }

    fn validate_in_repository(&self, context: &ForgeCacheContext, repository: &StableRepositoryId) -> Result<(), &'static str> {
        if self.origin != context.repository.origin || &self.repository != repository
            || self.repository.provider() != context.repository.id.provider() || self.account != context.account
            || context.authorization_generation == 0 || context.authorization_generation > i64::MAX as u64
            || context.binding_generation.is_some_and(|n| n == 0 || n > i64::MAX as u64)
            || context.origin_revision == 0 || context.origin_revision > i64::MAX as u64
            || context.ca_policy.as_ref().is_some_and(|p| !opaque_id(&p.0)) {
            return Err("resource does not match the authorized origin/repository/account context");
        }
        let account = self.account.0.as_bytes();
        if account.len() != 36 || !account.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-', _ => b.is_ascii_digit() || (b'a'..=b'f').contains(b),
        }) { return Err("invalid canonical forge account identity"); }
        if !stable_identity(&self.repository) { return Err("invalid stable repository identity"); }
        let numeric = |id: &str, number: &Option<String>| positive_decimal(id) && number.as_ref().is_none_or(|n| positive_decimal(n))
            && (!matches!(self.kind, ForgeResourceKind::Issue | ForgeResourceKind::Review | ForgeResourceKind::Milestone | ForgeResourceKind::WorkItem) || number.is_some());
        let github = self.repository.provider() == crate::ForgeKind::Github;
        let valid = match &self.resource {
            ForgeResourceId::Github { id, node_id, number } => github && numeric(id, number)
                && node_id.as_ref().is_none_or(|n| opaque_id(n))
                && !matches!(self.kind, ForgeResourceKind::Tag | ForgeResourceKind::ReviewThread | ForgeResourceKind::ProjectItem | ForgeResourceKind::WorkItem),
            ForgeResourceId::Gitlab { id, number } => !github && numeric(id, number)
                && !matches!(self.kind, ForgeResourceKind::Tag | ForgeResourceKind::ReviewThread | ForgeResourceKind::Release | ForgeResourceKind::ProjectItem),
            ForgeResourceId::GithubNode { node_id } => github && opaque_id(node_id)
                && matches!(self.kind, ForgeResourceKind::ReviewThread | ForgeResourceKind::ProjectItem),
            ForgeResourceId::GitlabDiscussion { discussion_id } => !github && opaque_id(discussion_id) && self.kind == ForgeResourceKind::ReviewThread,
            ForgeResourceId::GitlabRelease { tag_name } => !github && opaque_id(tag_name) && self.kind == ForgeResourceKind::Release,
            ForgeResourceId::GitlabBoardItem { board_id, issue_id } => !github && positive_decimal(board_id) && positive_decimal(issue_id) && self.kind == ForgeResourceKind::ProjectItem,
            ForgeResourceId::GithubTag { name } => github && opaque_id(name) && self.kind == ForgeResourceKind::Tag,
            ForgeResourceId::GitlabTag { name } => !github && opaque_id(name) && self.kind == ForgeResourceKind::Tag,
        };
        if !valid { return Err("resource provider ID and resource kind disagree"); }
        if self.kind == ForgeResourceKind::Repository {
            match &self.resource {
                ForgeResourceId::Github { id, .. } | ForgeResourceId::Gitlab { id, .. } if id == self.repository.provider_id() => {},
                _ => return Err("repository resource ID does not match the stable repository"),
            }
            if let (StableRepositoryId::Github { node_id: expected, .. }, ForgeResourceId::Github { node_id: Some(node), .. }) = (&self.repository, &self.resource) {
                if node != expected { return Err("repository resource node ID does not match the stable repository"); }
            }
        }
        let origin = url::Url::parse(&self.origin.0).map_err(|_| "invalid canonical forge origin")?;
        let destination = url::Url::parse(&self.web_url).map_err(|_| "invalid resource destination")?;
        let safe = |u: &url::Url| {
            let loopback = u.scheme() == "http" && u.host_str()
                .and_then(|host| host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
                .is_some_and(|ip| ip.is_loopback());
            (u.scheme() == "https" || loopback) && u.host_str().is_some()
                && u.username().is_empty() && u.password().is_none() && u.query().is_none()
        };
        let prefix = origin.path().trim_end_matches('/');
        let within = destination.path() == prefix || destination.path().strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'));
        if !safe(&origin) || origin.fragment().is_some() || origin.as_str().trim_end_matches('/') != self.origin.0
            || !safe(&destination) || destination.as_str() != self.web_url || destination.origin() != origin.origin() || !within {
            return Err("resource destination is not canonical within the explicit forge deployment");
        }
        Ok(())
    }
}

impl ForgeResource {
    pub fn validate_for(&self, context: &ForgeCacheContext) -> Result<(), &'static str> {
        self.handle.validate_for(context)?;
        self.validate_payload_identity()?;
        self.data.try_for_each_relation(
            |handle| handle.validate_in_repository(context, &handle.repository),
            |repository| {
                if repository.origin != context.repository.origin || repository.id.provider() != context.repository.id.provider() || !stable_identity(&repository.id) {
                    return Err("related repository belongs to another deployment/provider or has invalid identity");
                }
                Ok(())
            },
        )
    }
}

/// The owning thread supplies repository and actor authority. No arbitrary API URL input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeResourcesRequest {
    ResolveReview { number: String },
    Read { handle: ForgeResourceHandle, offline: bool },
}

impl ForgeResourcesRequest {
    /// The model and UI decode the same intent, rather than separate URL-based APIs.
    pub fn model_parameters() -> Result<serde_json::Value, serde_json::Error> {
        let mut schema = schemars::schema_for!(Self);
        schema.insert("type".into(), serde_json::Value::String("object".into()));
        serde_json::to_value(schema)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeResourcesResponse {
    pub snapshot: ForgeResourceSnapshot,
    /// Handle-only action. Its payload is reauthorized in the owning thread before any read.
    pub link: String,
}
