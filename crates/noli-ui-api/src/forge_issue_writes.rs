//! Issue write intent and durable local drafts. Neither type grants permission to send.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeReadOwner, ForgeResourceHandle};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueMutation {
    Gitlab { mutation: crate::ForgeGitlabIssueMutation },
    UploadAttachment { asset: crate::ForgeSelectedReleaseAsset },
    DeleteOwnAttachment { attachment_id: String, expected_sha256: String, confirmed: bool },
    Create { title: String, body: String },
    Edit { title: Option<String>, body: Option<String> },
    Comment { body: String },
    EditOwnComment { comment: ForgeResourceHandle, body: String, expected_body: String, expected_updated_at: String },
    DeleteOwnComment { comment: ForgeResourceHandle, expected_body: String, expected_updated_at: String },
    Lock { locked: bool, reason: Option<ForgeIssueLockReason>, expected_locked: bool },
    Subscription { subscribed: bool, expected_subscribed: bool },
    Close { reason: ForgeIssueCloseReason },
    Github { mutation: crate::ForgeGithubIssueMutation },
    AddLabels { labels: Vec<String> },
    RemoveLabel { label: String },
    Assignees { users: Vec<String> },
    /// Set at most one of `milestone`, `number` or `title`; none clears the milestone.
    /// Noli resolves `number` and `title` against the repository's milestones before
    /// approval and journals only the native ID.
    Milestone {
        /// Native milestone ID, as in issue reads and the repository metadata picker.
        milestone: Option<String>,
        /// Per-project milestone number shown in its URL (GitLab `/-/milestones/<number>`,
        /// GitHub `/milestone/<number>`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number: Option<String>,
        /// Exact milestone title.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    AddSubIssue { child: ForgeResourceHandle },
    State { closed: bool },
    Lifecycle { operation: crate::ForgeIssueLifecycleMutation },
}

impl ForgeIssueMutation {
    pub fn draftable(&self) -> bool { !matches!(self, Self::State { .. } | Self::AddSubIssue { .. } | Self::DeleteOwnComment { .. } | Self::Lock { .. } | Self::Subscription { .. } | Self::Close { .. } | Self::Github { .. } | Self::Lifecycle { .. } | Self::Gitlab { .. } | Self::UploadAttachment {..} | Self::DeleteOwnAttachment {..}) }
    pub fn low_impact(&self) -> bool {
        matches!(self, Self::Comment { .. } | Self::EditOwnComment { .. } | Self::AddLabels { .. } | Self::RemoveLabel { .. } | Self::Assignees { .. })
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        fn text(value: &str) -> bool { value.len() <= 128 * 1024 && !value.contains("noli-op:") && !value.contains('\0') }
        fn label(value: &str) -> bool { !value.is_empty() && value.len() <= 256 && !value.contains(',') && !value.chars().any(char::is_control) }
        fn values(values: &[String]) -> bool { values.len() <= 100 && values.windows(2).all(|pair| pair[0] < pair[1]) && values.iter().all(|value| label(value)) }
        let valid = match self {
            Self::Gitlab { mutation } => mutation.validate(),
            Self::UploadAttachment {asset} => crate::valid_issue_attachment_selection(asset),
            Self::DeleteOwnAttachment {attachment_id,expected_sha256,confirmed} => *confirmed && attachment_id.parse::<u64>().is_ok_and(|v| v > 0 && v.to_string() == *attachment_id) && expected_sha256.len() == 64 && expected_sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            Self::Create { title, body } => !title.trim().is_empty() && title.len() <= 1024 && text(title) && text(body),
            Self::Edit { title, body } => (title.is_some() || body.is_some()) && title.as_ref().is_none_or(|v| !v.trim().is_empty() && v.len() <= 1024 && text(v)) && body.as_ref().is_none_or(|v| text(v)),
            Self::Comment { body } | Self::EditOwnComment { body, .. } => !body.trim().is_empty() && text(body),
            Self::DeleteOwnComment { expected_body, expected_updated_at, .. } => expected_body.len() <= 128 * 1024 && !expected_body.contains('\0') && !expected_updated_at.is_empty() && expected_updated_at.len() <= 128,
            Self::Lock { locked, reason, .. } => *locked || reason.is_none(),
            Self::Subscription { .. } | Self::Close { .. } => true,
            Self::Github {mutation} => mutation.validate().is_ok(),
            Self::AddLabels { labels } => !labels.is_empty() && values(labels),
            Self::RemoveLabel { label: value } => label(value),
            Self::Assignees { users } => values(users),
            Self::Milestone { milestone, number, title } => {
                let id = |v: &String| !v.starts_with('0') && v.parse::<u64>().is_ok_and(|id| id > 0);
                [milestone.is_some(), number.is_some(), title.is_some()].into_iter().filter(|set| *set).count() <= 1
                    && milestone.as_ref().is_none_or(id) && number.as_ref().is_none_or(id)
                    && title.as_ref().is_none_or(|v| !v.trim().is_empty() && v.len() <= 255 && !v.chars().any(char::is_control))
            },
            Self::AddSubIssue { .. } | Self::State { .. } => true,
            Self::Lifecycle { operation } => return operation.validate(),
        };
        if valid { Ok(()) } else { Err("Issue change is empty, invalid or exceeds its bound.") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeIssueCloseReason { Completed, NotPlanned, Duplicate }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeIssueLockReason { OffTopic, TooHeated, Resolved, Spam }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueLifecycleSnapshot {
    pub handle: ForgeResourceHandle,
    pub updated_at: String,
    pub locked: bool,
    pub lock_reason: Option<ForgeIssueLockReason>,
    pub subscribed: bool,
    pub close_reason: Option<ForgeIssueCloseReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueWriteEvidence {
    Gitlab { evidence: crate::ForgeGitlabIssueEvidence },
    AttachmentUploaded { attachment: crate::ForgeIssueAttachment, sha256: String },
    AttachmentDeleted { attachment_id: String, sha256: String },
    Text { result: ForgeResourceHandle, native_id: String, author_id: String, marker: String },
    Edit { title: Option<String>, body: Option<String> },
    CommentEdit { comment: ForgeResourceHandle, body: String, author_id: String },
    CommentDeleted { comment: ForgeResourceHandle, author_id: String },
    Lock { locked: bool, reason: Option<ForgeIssueLockReason> },
    Subscription { subscribed: bool },
    Close { reason: ForgeIssueCloseReason },
    Github { mutation: crate::ForgeGithubIssueMutation },
    LabelsAdded { labels: Vec<String> },
    LabelRemoved { label: String },
    Assignees { users: Vec<String> },
    Milestone { milestone: Option<String> },
    SubIssue { child: ForgeResourceHandle },
    State { closed: bool },
    Lifecycle { evidence: crate::ForgeIssueLifecycleEvidence },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueWriteSnapshot {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub milestone: Option<String>,
    pub updated_at: String,
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueCommentObservation {
    pub handle: ForgeResourceHandle,
    pub author_id: String,
    pub body: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueDraftContent {
    pub target: ForgeResourceHandle,
    pub mutation: ForgeIssueMutation,
    pub base: Option<ForgeIssueWriteSnapshot>,
}
impl ForgeIssueDraftContent {
    pub fn validate(&self, context: &ForgeCacheContext) -> Result<(), &'static str> {
        self.target.validate_for(context)?;
        self.mutation.validate()?;
        let expected_kind = if matches!(self.mutation, ForgeIssueMutation::Create { .. }) { crate::ForgeResourceKind::Repository } else { crate::ForgeResourceKind::Issue };
        if self.target.kind != expected_kind { return Err("Draft target does not match its issue operation."); }
        if !self.mutation.draftable() { return Err("State and hierarchy changes cannot be saved as offline drafts."); }
        if matches!(self.mutation, ForgeIssueMutation::Create { .. }) != self.base.is_none() { return Err("An existing issue draft requires its upstream observation."); }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueDraft {
    pub id: String,
    pub owner: ForgeReadOwner,
    pub context: ForgeCacheContext,
    pub revision: u64,
    pub content: ForgeIssueDraftContent,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueDraftPage { pub drafts: Vec<ForgeIssueDraft>, pub next: Option<String> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueDraftRequest {
    Save { id: String, expected_revision: Option<u64>, content: ForgeIssueDraftContent },
    List { after: Option<String> },
    Delete { id: String, expected_revision: u64 },
    Rebase { id: String, expected_revision: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueDraftRebase {
    pub draft: ForgeIssueDraft,
    pub current: Option<ForgeIssueWriteSnapshot>,
    pub mutation: ForgeIssueMutation,
    /// Fields modified upstream since the draft was saved. The user must review them.
    pub changed_upstream: Vec<String>,
    pub conflicting_fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", content = "data", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueDraftResponse { Saved(ForgeIssueDraft), List(ForgeIssueDraftPage), Deleted, Rebased(ForgeIssueDraftRebase) }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueWriteReadResponse {
    pub owner: ForgeReadOwner,
    pub context: ForgeCacheContext,
    pub target: ForgeResourceHandle,
    pub snapshot: ForgeIssueWriteSnapshot,
    pub comments: Option<Vec<ForgeIssueCommentObservation>>,
}

impl ForgeIssueWriteEvidence {
    pub fn matches(&self, mutation: &ForgeIssueMutation, identity: &crate::ForgeMutationIdentity) -> bool {
        use ForgeIssueMutation as M;
        match (mutation,self) {
            (M::Gitlab { mutation }, Self::Gitlab { evidence }) => evidence.matches(mutation, identity),
            (M::UploadAttachment {asset},Self::AttachmentUploaded {attachment,sha256}) => sha256 == &asset.sha256 && attachment.name == asset.name && !attachment.id.is_empty() && (attachment.url.starts_with("/uploads/") || attachment.url.starts_with("https://")),
            (M::DeleteOwnAttachment {attachment_id,expected_sha256,confirmed:true},Self::AttachmentDeleted {attachment_id:actual,sha256}) => attachment_id == actual && expected_sha256 == sha256,
            (M::Create {..} | M::Comment {..},Self::Text {result,native_id,author_id,marker}) => {
                let expected_kind = if matches!(mutation,M::Create {..}) {crate::ForgeResourceKind::Issue} else {crate::ForgeResourceKind::Comment};
                let result_id = match &result.resource {crate::ForgeResourceId::Github {id,..} | crate::ForgeResourceId::Gitlab {id,..} => Some(id),_=>None};
                result.kind == expected_kind && result.validate_for(&identity.context).is_ok() && result_id == Some(native_id)
                    && author_id == &identity.actor.user_id && marker == &format!("<!-- noli-op:{}:{} -->",identity.operation_id,identity.payload_digest)
            },
            (M::Edit {title,body},Self::Edit {title:actual_title,body:actual_body}) => title == actual_title && body == actual_body,
            (M::EditOwnComment {comment,body,..},Self::CommentEdit {comment:actual,body:actual_body,author_id}) => comment.same_resource(actual) && body == actual_body && author_id == &identity.actor.user_id,
            (M::DeleteOwnComment {comment,..},Self::CommentDeleted {comment:actual,author_id}) => comment.same_resource(actual) && author_id == &identity.actor.user_id,
            (M::Lock {locked,reason,..},Self::Lock {locked:actual,reason:actual_reason}) => locked == actual && reason == actual_reason,
            (M::Subscription {subscribed,..},Self::Subscription {subscribed:actual}) => subscribed == actual,
            (M::Close {reason},Self::Close {reason:actual}) => reason == actual,
            (M::Github {mutation},Self::Github {mutation:actual}) => mutation == actual,
            (M::AddLabels {labels},Self::LabelsAdded {labels:actual}) => labels == actual,
            (M::RemoveLabel {label},Self::LabelRemoved {label:actual}) => label == actual,
            (M::Assignees {users},Self::Assignees {users:actual}) => users == actual,
            (M::Milestone {milestone,number:None,title:None},Self::Milestone {milestone:actual}) => milestone == actual,
            (M::AddSubIssue {child},Self::SubIssue {child:actual}) => child.same_resource(actual),
            (M::State {closed},Self::State {closed:actual}) => closed == actual,
            (M::Lifecycle { operation }, Self::Lifecycle { evidence }) => evidence.matches(operation, identity),
            _ => false,
        }
    }
}
