//! GitHub issue metadata and relationship deltas. Native IDs never grant authority.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::ForgeResourceHandle;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeGithubIssueMutation {
    IssueType { issue_type: Option<String>, expected_type: Option<String> },
    Parent { parent: Option<ForgeResourceHandle>, expected_parent: Option<ForgeResourceHandle> },
    SubIssue { child: ForgeResourceHandle, present: bool, expected_present: bool },
    Dependency { issue: ForgeResourceHandle, direction: ForgeGithubDependencyDirection, present: bool, expected_present: bool },
    Project { project_id: String, present: bool, expected_present: bool },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeGithubDependencyDirection { BlockedBy, Blocking }
impl ForgeGithubIssueMutation {
    pub fn validate(&self) -> Result<(), &'static str> {
        let id = |value: &String| !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control);
        let valid = match self {
            Self::IssueType {issue_type,expected_type} => issue_type.as_ref().is_none_or(id) && expected_type.as_ref().is_none_or(id),
            Self::Project {project_id,..} => id(project_id),
            _ => true,
        };
        if valid {Ok(())} else {Err("Invalid GitHub issue field identity.")}
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeGithubIssueMetadata {
    pub handle: ForgeResourceHandle,
    pub issue_type: Option<String>,
    pub available_types: Vec<ForgeGithubIssueType>,
    pub parent: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeGithubIssueType { pub id: String, pub name: String }
