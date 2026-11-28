//! GitLab-only issue and incident fields. No local filename or file content is accepted.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeIssue, ForgeIssuePage, ForgeResourceHandle, ForgeSelectedReleaseAsset};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeGitlabIssueType { Issue, Incident }

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeGitlabIssueFields {
    pub confidential: Option<bool>,
    /// Empty clears the due date; otherwise a canonical YYYY-MM-DD calendar day.
    pub due_date: Option<String>,
    pub weight: Option<u32>,
    pub assignee_ids: Option<Vec<String>>,
    pub labels: Option<Vec<String>>,
    pub milestone_id: Option<String>,
    pub epic_id: Option<String>,
    /// Create only: resolve discussions of this merge request's project IID.
    pub merge_request_to_resolve_discussions_of: Option<String>,
}
impl ForgeGitlabIssueFields {
    pub fn validate(&self) -> bool {
        let id = |v: &String| v == "0" || (!v.starts_with('0') && v.parse::<u64>().is_ok_and(|n| n > 0));
        self.due_date.as_ref().is_none_or(|v| v.is_empty() || canonical_day(v))
            && self.assignee_ids.as_ref().is_none_or(|v| v.len() <= 100 && v.iter().all(|value| value != "0" && id(value)) && v.windows(2).all(|p| p[0] < p[1]))
            && self.labels.as_ref().is_none_or(|v| v.len() <= 100 && v.iter().all(|s| !s.is_empty() && s.len() <= 256 && !s.contains(',') && !s.chars().any(char::is_control)) && v.windows(2).all(|p| p[0] < p[1]))
            && self.milestone_id.as_ref().is_none_or(id) && self.epic_id.as_ref().is_none_or(id)
            && self.merge_request_to_resolve_discussions_of.as_ref().is_none_or(|v| v != "0" && id(v))
    }
}
fn canonical_day(v: &str) -> bool {
    let b = v.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i,b)| i == 4 || i == 7 || b.is_ascii_digit()) { return false; }
    let Ok(y) = v[..4].parse::<u32>() else { return false; };
    let Ok(m) = v[5..7].parse::<usize>() else { return false; };
    let Ok(d) = v[8..].parse::<u32>() else { return false; };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = [31, if leap {29} else {28},31,30,31,30,31,31,30,31,30,31];
    y > 0 && (1..=12).contains(&m) && d > 0 && d <= days[m - 1]
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeGitlabIssueMutation {
    Create { issue_type: ForgeGitlabIssueType, title: String, body: String, fields: ForgeGitlabIssueFields },
    Update { issue_type: ForgeGitlabIssueType, title: Option<String>, body: Option<String>, fields: ForgeGitlabIssueFields },
    DeleteIncident { confirmed: bool },
    TimeTracking { issue_type: ForgeGitlabIssueType, change: ForgeIssueTimeChange, expected_estimate: u64, expected_spent: i64 },
    Link { target: ForgeResourceHandle, link_type: ForgeGitlabIssueLinkType },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueTimeChange {
    Estimate { seconds: u64 },
    Spend { seconds: i64, summary: Option<String> },
    ResetEstimate { confirmed: bool },
    ResetSpent { confirmed: bool },
}
impl ForgeGitlabIssueMutation {
    pub fn creates(&self) -> bool { matches!(self, Self::Create {..}) }
    pub fn validate(&self) -> bool {
        let text = |s: &str| s.len() <= 128 * 1024 && !s.contains('\0') && !s.contains("noli-op:");
        let title = |s: &String| !s.trim().is_empty() && s.len() <= 1024 && text(s);
        match self {
            Self::Create {title:t,body,fields,..} => title(t) && text(body) && fields.validate(),
            Self::Update {title:t,body,fields,..} => t.as_ref().is_none_or(title) && body.as_deref().is_none_or(text) && fields.validate() && fields.merge_request_to_resolve_discussions_of.is_none() && (t.is_some() || body.is_some() || fields != &ForgeGitlabIssueFields::default()),
            Self::DeleteIncident {confirmed} => *confirmed,
            Self::TimeTracking {change,..} => match change {
                ForgeIssueTimeChange::Estimate {seconds} => *seconds > 0 && *seconds <= i32::MAX as u64,
                ForgeIssueTimeChange::Spend {seconds,summary} => *seconds != 0 && seconds.unsigned_abs() <= i32::MAX as u64 && summary.as_deref().is_none_or(|s| s.len() <= 1024 && text(s)),
                ForgeIssueTimeChange::ResetEstimate {confirmed} | ForgeIssueTimeChange::ResetSpent {confirmed} => *confirmed,
            },
            Self::Link {..} => true,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIncidentRead {
    List { state: String, search: String, page: u32 },
    Detail { handle: ForgeResourceHandle },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIncidentData { List(ForgeIssuePage<ForgeIssue>), Detail(ForgeIssue) }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueAttachment { pub id: String, pub markdown: String, pub url: String, pub name: String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeGitlabIssueEvidence {
    Created { result: ForgeResourceHandle, marker: String, author_id: String },
    Updated { mutation: Box<ForgeGitlabIssueMutation> },
    DeletedIncident,
    TimeTracking { time_estimate: u64, total_time_spent: i64 },
    Linked { target: ForgeResourceHandle, link_type: ForgeGitlabIssueLinkType },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeGitlabIssueLinkType { RelatesTo, Blocks, IsBlockedBy }
impl ForgeGitlabIssueLinkType {
    pub fn as_str(self) -> &'static str { match self { Self::RelatesTo => "relates_to", Self::Blocks => "blocks", Self::IsBlockedBy => "is_blocked_by" } }
}
impl ForgeGitlabIssueEvidence {
    pub fn matches(&self, mutation: &ForgeGitlabIssueMutation, identity: &crate::ForgeMutationIdentity) -> bool {
        use ForgeGitlabIssueMutation as M;
        match (mutation, self) {
            (M::Create {..}, Self::Created {result,marker,author_id}) => result.kind == crate::ForgeResourceKind::Issue && result.validate_for(&identity.context).is_ok() && author_id == &identity.actor.user_id && marker == &format!("<!-- noli-op:{}:{} -->",identity.operation_id,identity.payload_digest),
            (M::Update {..}, Self::Updated {mutation: observed}) => observed.as_ref() == mutation,
            (M::DeleteIncident {confirmed:true}, Self::DeletedIncident) => true,
            (M::Link {target,link_type}, Self::Linked {target:actual,link_type:actual_type}) => target.same_resource(actual) && link_type == actual_type,
            (M::TimeTracking {change,expected_estimate,expected_spent,..}, Self::TimeTracking {time_estimate,total_time_spent}) => match change {
                ForgeIssueTimeChange::Estimate {seconds} => time_estimate == seconds && total_time_spent == expected_spent,
                ForgeIssueTimeChange::Spend {seconds,..} => expected_spent.checked_add(*seconds) == Some(*total_time_spent) && time_estimate == expected_estimate,
                ForgeIssueTimeChange::ResetEstimate {confirmed:true} => *time_estimate == 0 && total_time_spent == expected_spent,
                ForgeIssueTimeChange::ResetSpent {confirmed:true} => *total_time_spent == 0 && time_estimate == expected_estimate,
                _ => false,
            },
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeGitlabIssueObservation {
    pub handle: ForgeResourceHandle,
    pub issue_type: ForgeGitlabIssueType,
    pub updated_at: String,
    pub confidential: bool,
    pub due_date: Option<String>,
    pub weight: Option<u32>,
    pub time_estimate: u64,
    pub total_time_spent: i64,
    pub epic_id: Option<String>,
}

pub fn valid_issue_attachment_selection(asset: &ForgeSelectedReleaseAsset) -> bool {
    asset.size > 0 && asset.size <= 32 * 1024 * 1024 - 1024
        && [asset.selection_id.as_str(),asset.sha256.as_str()].into_iter().all(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        && !asset.name.is_empty() && asset.name.len() <= 180 && asset.name.chars().all(|c| c.is_ascii_alphanumeric() || "-_. ".contains(c))
}
