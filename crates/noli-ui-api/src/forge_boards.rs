//! Native Projects and board scopes. These intents never authorize a mutation.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeCacheContext, ForgeCollectionSnapshot, ForgeReadOwner, ForgeResourceHandle};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeBoardId { Github { project_id: String }, Gitlab { board_id: String } }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeBoardSummary { pub id: ForgeBoardId, pub name: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeBoardOption { pub id: String, pub name: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProjectFieldKind {
    SingleSelect { options: Vec<ForgeBoardOption> },
    Iteration { iterations: Vec<ForgeBoardOption> },
    Number, Text, Date,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectField { pub id: String, pub name: String, pub kind: ForgeProjectFieldKind }

/// Numbers retain the provider's decimal representation across Rust and JavaScript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProjectValue { SingleSelect(String), Iteration(String), Number(String), Text(String), Date(String) }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectFieldValue { pub field_id: String, pub value: ForgeProjectValue }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeBoardListScope {
    Label { name: String }, Milestone { id: String }, Assignee { id: String }, Iteration { id: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeBoardList { pub id: String, pub name: String, pub scope: ForgeBoardListScope }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeGitlabBoardScope {
    pub labels: Vec<String>, pub milestone_id: Option<String>, pub assignee_id: Option<String>,
    pub iteration_id: Option<String>, pub weight: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeBoardDefinition {
    Github { project_id: String, name: String, can_update: bool, fields: Vec<ForgeProjectField> },
    /// Only lists actually exposed by this account and deployment are returned.
    Gitlab { board_id: String, name: String, can_update: bool, scope: ForgeGitlabBoardScope, lists: Vec<ForgeBoardList> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeBoardItem {
    pub handle: ForgeResourceHandle,
    pub issue: ForgeResourceHandle,
    pub title: String,
    pub updated_at: String,
    pub fields: Vec<ForgeProjectFieldValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeBoardPage<T> { pub items: Vec<T>, pub next: Option<String>, pub truncated: bool }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeBoardRead {
    Discover { after: Option<String> },
    Definition { board: ForgeBoardId },
    Items { board: ForgeBoardId, list_id: Option<String>, after: Option<String> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeBoardsRequest { pub read: ForgeBoardRead, pub offline: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeBoardData { Boards(ForgeBoardPage<ForgeBoardSummary>), Definition(ForgeBoardDefinition), Items(ForgeBoardPage<ForgeBoardItem>) }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeBoardsResponse { pub owner: ForgeReadOwner, pub context: ForgeCacheContext, pub snapshot: ForgeCollectionSnapshot<ForgeBoardData> }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeBoardMutation {
    ProjectField { project_id: String, field: ForgeProjectField, expected: Option<ForgeProjectValue>, value: Option<ForgeProjectValue> },
    Move { board_id: String, source: ForgeBoardList, target: ForgeBoardList },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeBoardWriteEvidence {
    ProjectField { project_id: String, field_id: String, value: Option<ForgeProjectValue> },
    Move { board_id: String, source: ForgeBoardListScope, target: ForgeBoardListScope },
}

impl ForgeBoardMutation {
    pub fn validate(&self) -> Result<(), &'static str> {
        let id = |value: &str| !value.is_empty() && value.len() <= 256 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-=".contains(&b));
        let decimal = |value: &str| !value.starts_with('0') && value.parse::<u64>().is_ok_and(|v| v > 0);
        let scope = |scope: &ForgeBoardListScope| match scope {
            ForgeBoardListScope::Label { name } => !name.is_empty() && name.len() <= 256 && !name.contains(',') && !name.chars().any(char::is_control),
            ForgeBoardListScope::Milestone { id } | ForgeBoardListScope::Assignee { id } | ForgeBoardListScope::Iteration { id } => decimal(id),
        };
        match self {
            Self::ProjectField { project_id, field, expected, value } if id(project_id) && id(&field.id) && expected != value => {
                for value in [expected, value].into_iter().flatten() {
                    let valid = match (&field.kind, value) {
                        (ForgeProjectFieldKind::SingleSelect { options }, ForgeProjectValue::SingleSelect(value)) => options.iter().any(|v| &v.id == value),
                        (ForgeProjectFieldKind::Iteration { iterations }, ForgeProjectValue::Iteration(value)) => iterations.iter().any(|v| &v.id == value),
                        (ForgeProjectFieldKind::Number, ForgeProjectValue::Number(value)) => value.len() <= 128 && value.parse::<f64>().is_ok_and(f64::is_finite),
                        (ForgeProjectFieldKind::Text, ForgeProjectValue::Text(value)) => value.len() <= 1024 && !value.contains('\0'),
                        (ForgeProjectFieldKind::Date, ForgeProjectValue::Date(value)) => valid_board_date(value),
                        _ => false,
                    };
                    if !valid { return Err("The value does not match the native project field."); }
                }
                Ok(())
            },
            Self::Move { board_id, source, target } if decimal(board_id) && decimal(&source.id) && decimal(&target.id) && source.id != target.id && source.scope != target.scope && scope(&source.scope) && scope(&target.scope) => Ok(()),
            _ => Err("Invalid or unchanged board edit."),
        }
    }
}

pub fn valid_board_date(value: &str) -> bool {
    if value.len() != 10 || !value.bytes().enumerate().all(|(i,b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() }) { return false; }
    let year = value[..4].parse::<u32>().unwrap_or(0);
    let month = value[5..7].parse::<usize>().unwrap_or(0);
    let day = value[8..].parse::<u32>().unwrap_or(0);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    year > 0 && (1..=12).contains(&month) && day > 0 && day <= days[month - 1]
}
