//! Native Projects and issue-board lifecycle. Snapshots are approved input, not authority.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{ForgeBoardPage, ForgeCacheContext, ForgeCollectionSnapshot, ForgeGitlabBoardScope, ForgeProjectField, ForgeProjectFieldValue, ForgeProjectValue, ForgeReadOwner};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeProjectOwnerKind { User, Organization }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectOwner { pub id: String, pub login: String, pub kind: ForgeProjectOwnerKind }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectTeam { pub id: String, pub database_id: String, pub organization: ForgeProjectOwner, pub slug: String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectSettings { pub title: String, pub description: String, pub readme: String, pub public: bool, pub closed: bool, pub template: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectSnapshot { pub id: String, pub number: String, pub owner: ForgeProjectOwner, pub settings: ForgeProjectSettings, pub updated_at: String, pub can_update: bool, pub repositories: Vec<String>, pub teams: Vec<String> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProjectItemContent { Draft { id: String, title: String, body: String }, Task { id: String, repository_id: String, title: String }, Redacted }
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeProjectNativeFieldKind { Labels, Milestone, PullRequests, Repository, Reviewers, Users }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectNativeFieldNode { pub id: String, pub name: String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectNativeFieldValue { pub field_id: String, pub kind: ForgeProjectNativeFieldKind, pub nodes: Vec<ForgeProjectNativeFieldNode> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectItemSnapshot { pub id: String, pub project_id: String, pub updated_at: String, pub archived: bool, pub content: ForgeProjectItemContent, pub fields: Vec<ForgeProjectFieldValue>, pub native_fields: Vec<ForgeProjectNativeFieldValue> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeProjectNewFieldKind { Text, Number, Date, SingleSelect { options: Vec<String> } }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProjectLifecycleField { Custom { field: ForgeProjectField, updated_at: String }, Native { id: String, name: String, data_type: String, updated_at: String } }
impl ForgeProjectLifecycleField {
    pub fn id(&self) -> &str { match self {Self::Custom {field,..}=>&field.id,Self::Native {id,..}=>id} }
    pub fn name(&self) -> &str { match self {Self::Custom {field,..}=>&field.name,Self::Native {name,..}=>name} }
    pub fn updated_at(&self) -> &str {match self {Self::Custom {updated_at,..} | Self::Native {updated_at,..}=>updated_at}}
    pub fn custom(&self) -> Option<&ForgeProjectField> {match self {Self::Custom {field,..}=>Some(field),Self::Native {..}=>None}}
    pub fn validate(&self) -> bool { project_id(self.id()) && project_text(self.name(),256,false) && project_text(self.updated_at(),64,false) && match self {Self::Custom {field,..}=>project_field(field),Self::Native {data_type,..}=>project_text(data_type,100,false) && data_type.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')} }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueBoardSettings { pub name: String, pub scope: ForgeGitlabBoardScope, pub hide_backlog_list: bool, pub hide_closed_list: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueBoardSnapshot { pub id: String, pub settings: ForgeIssueBoardSettings }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeIssueBoardListKind { Label(String), Assignee(String), Milestone(String), Iteration(String) }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ForgeIssueBoardLimitMetric { IssueCount, IssueWeights }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueBoardListSettings { pub position: u32, pub limit_metric: Option<ForgeIssueBoardLimitMetric>, pub max_issue_count: u32, pub max_issue_weight: u32 }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeIssueBoardListSnapshot { pub id: String, pub kind: ForgeIssueBoardListKind, pub settings: ForgeIssueBoardListSettings }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProjectMutation {
    Create { owner: ForgeProjectOwner, title: String },
    Copy { source: ForgeProjectSnapshot, source_fields: Vec<ForgeProjectLifecycleField>, source_items: Vec<ForgeProjectItemSnapshot>, owner: ForgeProjectOwner, title: String, include_drafts: bool },
    Edit { expected: ForgeProjectSnapshot, settings: ForgeProjectSettings },
    Template { expected: ForgeProjectSnapshot, template: bool },
    Delete { expected: ForgeProjectSnapshot },
    FieldCreate { project: ForgeProjectSnapshot, name: String, kind: ForgeProjectNewFieldKind },
    FieldDelete { project: ForgeProjectSnapshot, expected: ForgeProjectLifecycleField },
    ItemAdd { project: ForgeProjectSnapshot, content_id: String },
    ItemCreate { project: ForgeProjectSnapshot, title: String, body: String },
    ItemArchive { project: ForgeProjectSnapshot, expected: ForgeProjectItemSnapshot, archived: bool },
    ItemDelete { project: ForgeProjectSnapshot, expected: ForgeProjectItemSnapshot },
    ItemEdit { project: ForgeProjectSnapshot, expected: ForgeProjectItemSnapshot, title: String, body: String },
    ItemField { project: ForgeProjectSnapshot, expected: ForgeProjectItemSnapshot, field: ForgeProjectLifecycleField, value: Option<ForgeProjectValue> },
    RepositoryLink { expected: ForgeProjectSnapshot, repository_id: String, linked: bool },
    TeamLink { expected: ForgeProjectSnapshot, team: ForgeProjectTeam, linked: bool },
    BoardCreate { settings: ForgeIssueBoardSettings },
    BoardEdit { expected: ForgeIssueBoardSnapshot, settings: ForgeIssueBoardSettings },
    BoardDelete { expected: ForgeIssueBoardSnapshot },
    ListCreate { board: ForgeIssueBoardSnapshot, kind: ForgeIssueBoardListKind },
    ListEdit { board: ForgeIssueBoardSnapshot, expected: ForgeIssueBoardListSnapshot, settings: ForgeIssueBoardListSettings },
    ListDelete { board: ForgeIssueBoardSnapshot, expected: ForgeIssueBoardListSnapshot },
}
impl ForgeProjectMutation {
    pub fn is_destructive(&self) -> bool { matches!(self, Self::Delete {..} | Self::FieldDelete {..} | Self::ItemDelete {..} | Self::BoardDelete {..} | Self::ListDelete {..}) }
    pub fn validate(&self) -> Result<(), &'static str> { validate_project_mutation(self) }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProjectRead {
    Owners,
    Teams { owner: ForgeProjectOwner, after: Option<String> },
    Projects { owner: ForgeProjectOwner, after: Option<String>, closed: Option<bool> },
    Project { project_id: String },
    Fields { project_id: String, after: Option<String> },
    Items { project_id: String, after: Option<String> },
    Boards { page: u32 },
    Board { board_id: String },
    Lists { board_id: String, page: u32 },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectsRequest { pub read: ForgeProjectRead, pub offline: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProjectData {
    Owners(Vec<ForgeProjectOwner>), Teams(ForgeBoardPage<ForgeProjectTeam>), Projects(ForgeBoardPage<ForgeProjectSnapshot>), Project(ForgeProjectSnapshot), Fields(ForgeBoardPage<ForgeProjectLifecycleField>), Items(ForgeBoardPage<ForgeProjectItemSnapshot>), Boards(ForgeBoardPage<ForgeIssueBoardSnapshot>), Board(ForgeIssueBoardSnapshot), Lists(ForgeBoardPage<ForgeIssueBoardListSnapshot>),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeProjectsResponse { pub owner: ForgeReadOwner, pub context: ForgeCacheContext, pub snapshot: ForgeCollectionSnapshot<ForgeProjectData> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeProjectEvidence {
    Project { snapshot: ForgeProjectSnapshot }, DeletedProject { snapshot: ForgeProjectSnapshot },
    CopiedProject { snapshot: ForgeProjectSnapshot, fields: Vec<ForgeProjectLifecycleField>, items: Vec<ForgeProjectItemSnapshot> },
    Field { project_id: String, field: ForgeProjectField }, DeletedField { project_id: String, field: ForgeProjectLifecycleField },
    Item { snapshot: ForgeProjectItemSnapshot }, DeletedItem { snapshot: ForgeProjectItemSnapshot },
    Board { snapshot: ForgeIssueBoardSnapshot }, DeletedBoard { snapshot: ForgeIssueBoardSnapshot },
    List { board_id: String, snapshot: ForgeIssueBoardListSnapshot }, DeletedList { board_id: String, snapshot: ForgeIssueBoardListSnapshot },
}

fn project_id(v: &str) -> bool { !v.is_empty() && v.len() <= 256 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-=".contains(&b)) }
fn project_decimal(v: &str) -> bool { v.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == v) }
fn project_text(v: &str, max: usize, empty: bool) -> bool { (empty || !v.trim().is_empty()) && v.len() <= max && !v.contains('\0') }
fn project_owner(v: &ForgeProjectOwner) -> bool { project_id(&v.id) && !v.login.is_empty() && v.login.len() <= 100 && v.login.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') }
fn project_settings(v: &ForgeProjectSettings) -> bool { project_text(&v.title,256,false) && project_text(&v.description,1024,true) && project_text(&v.readme,65536,true) }
fn project_snapshot(v: &ForgeProjectSnapshot) -> bool { project_id(&v.id) && project_decimal(&v.number) && project_owner(&v.owner) && project_settings(&v.settings) && project_text(&v.updated_at,64,false) && v.repositories.len() <= 100 && v.teams.len() <= 100 && v.repositories.iter().chain(&v.teams).all(|v| project_id(v)) }
fn project_item(v: &ForgeProjectItemSnapshot) -> bool { project_id(&v.id) && project_id(&v.project_id) && project_text(&v.updated_at,64,false) && valid_project_item_fields(&v.fields) && valid_project_native_fields(&v.native_fields) && v.fields.len() + v.native_fields.len() <= 100 && !v.fields.iter().any(|field| v.native_fields.iter().any(|native| native.field_id == field.field_id)) && match &v.content {ForgeProjectItemContent::Draft {id,title,body}=>project_id(id) && project_text(title,256,false) && project_text(body,65536,true),ForgeProjectItemContent::Task {id,repository_id,title}=>project_id(id) && project_id(repository_id) && project_text(title,65536,true),ForgeProjectItemContent::Redacted=>true} }
fn project_field(v: &ForgeProjectField) -> bool { project_id(&v.id) && project_text(&v.name,256,false) && match &v.kind {crate::ForgeProjectFieldKind::SingleSelect {options} | crate::ForgeProjectFieldKind::Iteration {iterations:options}=>options.len() <= 100 && options.iter().enumerate().all(|(i,v)| project_id(&v.id) && project_text(&v.name,256,false) && !options[..i].iter().any(|old| old.id == v.id)),_=>true} }
fn project_board(v: &ForgeIssueBoardSettings) -> bool { project_text(&v.name,255,false) && v.scope.labels.len() <= 100 && v.scope.labels.iter().all(|v| project_text(v,255,false) && !v.contains(',')) && v.scope.labels.windows(2).all(|v| v[0] < v[1]) && v.scope.assignee_id.as_ref().is_none_or(|v| project_decimal(v)) && v.scope.milestone_id.as_ref().is_none_or(|v| project_decimal(v) || matches!(v.as_str(),"0" | "-1" | "-2" | "-3")) && v.scope.iteration_id.as_ref().is_none_or(|v| project_decimal(v) || matches!(v.as_str(),"0" | "-1" | "-2")) }
pub fn valid_project_board_settings(v: &ForgeIssueBoardSettings) -> bool { project_board(v) }
fn project_list(v: &ForgeIssueBoardListKind) -> bool { match v {ForgeIssueBoardListKind::Label(id) | ForgeIssueBoardListKind::Assignee(id) | ForgeIssueBoardListKind::Milestone(id) | ForgeIssueBoardListKind::Iteration(id)=>project_decimal(id)} }
fn validate_project_mutation(v: &ForgeProjectMutation) -> Result<(), &'static str> {
    use ForgeProjectMutation::*;
    let valid = match v {
        Create {owner,title}=>project_owner(owner) && project_text(title,256,false),
        Copy {source,source_fields,source_items,owner,title,..}=>project_snapshot(source) && project_owner(owner) && project_text(title,256,false) && source_fields.len() <= 1000 && source_items.len() <= 1000 && source_fields.iter().all(ForgeProjectLifecycleField::validate) && source_items.iter().all(|v| project_item(v) && v.project_id == source.id),
        Edit {expected,settings}=>project_snapshot(expected) && project_settings(settings) && expected.settings != *settings && expected.settings.template == settings.template,
        Template {expected,template}=>project_snapshot(expected) && expected.owner.kind == ForgeProjectOwnerKind::Organization && expected.settings.template != *template,
        Delete {expected}=>project_snapshot(expected),
        FieldCreate {project,name,kind}=>project_snapshot(project) && project_text(name,256,false) && match kind {ForgeProjectNewFieldKind::SingleSelect {options}=>!options.is_empty() && options.len() <= 100 && options.iter().enumerate().all(|(i,v)| project_text(v,256,false) && !options[..i].contains(v)),_=>true},
        FieldDelete {project,expected}=>project_snapshot(project) && expected.validate(),
        ItemAdd {project,content_id}=>project_snapshot(project) && project_id(content_id),
        ItemCreate {project,title,body}=>project_snapshot(project) && project_text(title,256,false) && project_text(body,65536,true),
        ItemArchive {project,expected,archived}=>project_snapshot(project) && project_item(expected) && expected.project_id == project.id && expected.archived != *archived,
        ItemDelete {project,expected}=>project_snapshot(project) && project_item(expected) && expected.project_id == project.id,
        ItemEdit {project,expected,title,body}=>project_snapshot(project) && project_item(expected) && expected.project_id == project.id && project_text(title,256,false) && project_text(body,65536,true) && matches!(&expected.content,ForgeProjectItemContent::Draft {title:old,body:old_body,..} if old != title || old_body != body),
        ItemField {project,expected,field,value}=>project_snapshot(project) && project_item(expected) && expected.project_id == project.id && field.validate() && valid_project_item_field_value(field,value.as_ref()) && !project_optional_value_eq(expected.fields.iter().find(|v| v.field_id == field.id()).map(|v| &v.value),value.as_ref()),
        RepositoryLink {expected,repository_id,linked}=>project_snapshot(expected) && project_id(repository_id) && expected.repositories.contains(repository_id) != *linked,
        TeamLink {expected,team,..}=>project_snapshot(expected) && project_id(&team.id) && project_decimal(&team.database_id) && team.organization == expected.owner && project_owner(&team.organization) && team.organization.kind == ForgeProjectOwnerKind::Organization && project_text(&team.slug,100,false) && team.slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        BoardCreate {settings}=>project_board(settings) && settings.scope.labels.is_empty() && settings.scope.milestone_id.is_none() && settings.scope.assignee_id.is_none() && settings.scope.iteration_id.is_none() && settings.scope.weight.is_none() && !settings.hide_backlog_list && !settings.hide_closed_list,
        BoardEdit {expected,settings}=>project_decimal(&expected.id) && project_board(&expected.settings) && project_board(settings) && settings.scope.iteration_id == expected.settings.scope.iteration_id && settings.scope.weight.is_none_or(|v| v <= 9) && expected.settings != *settings,
        BoardDelete {expected}=>project_decimal(&expected.id) && project_board(&expected.settings),
        ListCreate {board,kind}=>project_decimal(&board.id) && project_board(&board.settings) && project_list(kind),
        ListEdit {board,expected,settings}=>project_decimal(&board.id) && project_board(&board.settings) && project_decimal(&expected.id) && project_list(&expected.kind) && expected.settings.position != settings.position && expected.settings.limit_metric == settings.limit_metric && expected.settings.max_issue_count == settings.max_issue_count && expected.settings.max_issue_weight == settings.max_issue_weight,
        ListDelete {board,expected}=>project_decimal(&board.id) && project_board(&board.settings) && project_decimal(&expected.id) && project_list(&expected.kind),
    };
    if valid {Ok(())} else {Err("Invalid or unchanged native project operation.")}
}
fn same_project_identity(a: &ForgeProjectSnapshot, b: &ForgeProjectSnapshot) -> bool { a.id == b.id && a.number == b.number && a.owner == b.owner }
fn same_item_identity(a: &ForgeProjectItemSnapshot, b: &ForgeProjectItemSnapshot) -> bool { a.id == b.id && a.project_id == b.project_id }
impl ForgeProjectEvidence {
    pub fn matches(&self, operation: &ForgeProjectMutation) -> bool {
        use ForgeProjectMutation as M;
        let valid = match self {
            Self::Project {snapshot} | Self::DeletedProject {snapshot}=>project_snapshot(snapshot),
            Self::CopiedProject {snapshot,fields,items}=>project_snapshot(snapshot) && fields.len() <= 1000 && items.len() <= 1000 && fields.iter().all(ForgeProjectLifecycleField::validate) && items.iter().all(|v| project_item(v) && v.project_id == snapshot.id),
            Self::Field {project_id:id,field}=>project_id(id) && project_field(field),
            Self::DeletedField {project_id:id,field}=>project_id(id) && field.validate(),
            Self::Item {snapshot} | Self::DeletedItem {snapshot}=>project_item(snapshot),
            Self::Board {snapshot} | Self::DeletedBoard {snapshot}=>project_decimal(&snapshot.id) && project_board(&snapshot.settings),
            Self::List {board_id,snapshot} | Self::DeletedList {board_id,snapshot}=>project_decimal(board_id) && project_decimal(&snapshot.id) && project_list(&snapshot.kind),
        };
        if !valid || operation.validate().is_err() {return false;}
        match (self,operation) {
            (Self::Project {snapshot},M::Create {owner,title})=>&snapshot.owner == owner && snapshot.settings.title == *title && !snapshot.settings.closed && !snapshot.settings.template && !snapshot.settings.public && snapshot.settings.description.is_empty() && snapshot.settings.readme.is_empty() && snapshot.repositories.is_empty() && snapshot.teams.is_empty(),
            (Self::CopiedProject {snapshot,fields,items},M::Copy {source,source_fields,source_items,owner,title,include_drafts,..})=>snapshot.id != source.id && &snapshot.owner == owner && snapshot.settings.title == *title && copied_project_fields_match(source_fields,fields) && copied_project_items_match(source_items,items,*include_drafts) && copied_project_item_values_match(source_items,items,*include_drafts,source_fields,fields) && copied_project_native_values_match(source_items,items,*include_drafts,source_fields,fields),
            (Self::Project {snapshot},M::Edit {expected,settings})=>same_project_identity(snapshot,expected) && &snapshot.settings == settings && snapshot.repositories == expected.repositories && snapshot.teams == expected.teams,
            (Self::Project {snapshot},M::Template {expected,template}) => same_project_identity(snapshot,expected)
                && snapshot.settings.template == *template && snapshot.settings.title == expected.settings.title
                && snapshot.settings.description == expected.settings.description && snapshot.settings.readme == expected.settings.readme
                && snapshot.settings.public == expected.settings.public && snapshot.settings.closed == expected.settings.closed
                && snapshot.repositories == expected.repositories && snapshot.teams == expected.teams,
            (Self::DeletedProject {snapshot},M::Delete {expected})=>snapshot == expected,
            (Self::Field {project_id,field},M::FieldCreate {project,name,kind})=>project_id == &project.id && &field.name == name && match (&field.kind,kind) {(crate::ForgeProjectFieldKind::Text,ForgeProjectNewFieldKind::Text) | (crate::ForgeProjectFieldKind::Number,ForgeProjectNewFieldKind::Number) | (crate::ForgeProjectFieldKind::Date,ForgeProjectNewFieldKind::Date)=>true,(crate::ForgeProjectFieldKind::SingleSelect {options:a},ForgeProjectNewFieldKind::SingleSelect {options:b})=>a.iter().map(|v| &v.name).eq(b.iter()),_=>false},
            (Self::DeletedField {project_id,field},M::FieldDelete {project,expected})=>project_id == &project.id && field == expected,
            (Self::Item {snapshot},M::ItemAdd {project,content_id})=>snapshot.project_id == project.id && matches!(&snapshot.content,ForgeProjectItemContent::Task {id,..} if id == content_id),
            (Self::Item {snapshot},M::ItemCreate {project,title,body})=>snapshot.project_id == project.id && !snapshot.archived && matches!(&snapshot.content,ForgeProjectItemContent::Draft {title:t,body:b,..} if t == title && b == body),
            (Self::Item {snapshot},M::ItemArchive {expected,archived,..})=>same_item_identity(snapshot,expected) && snapshot.content == expected.content && snapshot.fields == expected.fields && snapshot.native_fields == expected.native_fields && snapshot.archived == *archived,
            (Self::Item {snapshot},M::ItemEdit {expected,title,body,..})=>same_item_identity(snapshot,expected) && snapshot.archived == expected.archived && snapshot.fields == expected.fields && snapshot.native_fields == expected.native_fields && matches!((&snapshot.content,&expected.content),(ForgeProjectItemContent::Draft {id,title:t,body:b},ForgeProjectItemContent::Draft {id:old,..}) if id == old && t == title && b == body),
            (Self::Item {snapshot},M::ItemField {expected,field,value,..})=>same_item_identity(snapshot,expected) && snapshot.archived == expected.archived && snapshot.content == expected.content && snapshot.native_fields == expected.native_fields && snapshot.fields.iter().filter(|v| v.field_id != field.id()).eq(expected.fields.iter().filter(|v| v.field_id != field.id())) && project_optional_value_eq(snapshot.fields.iter().find(|v| v.field_id == field.id()).map(|v| &v.value),value.as_ref()),
            (Self::DeletedItem {snapshot},M::ItemDelete {expected,..})=>snapshot == expected,
            (Self::Project {snapshot},M::RepositoryLink {expected,repository_id,linked})=>{let mut repositories = expected.repositories.clone(); repositories.retain(|v| v != repository_id); if *linked {repositories.push(repository_id.clone());} repositories.sort(); same_project_identity(snapshot,expected) && snapshot.settings == expected.settings && snapshot.teams == expected.teams && snapshot.repositories == repositories},
            (Self::Project {snapshot},M::TeamLink {expected,team,linked})=>{let mut teams = expected.teams.clone(); teams.retain(|v| v != &team.id); if *linked {teams.push(team.id.clone());} teams.sort(); same_project_identity(snapshot,expected) && snapshot.settings == expected.settings && snapshot.repositories == expected.repositories && snapshot.teams == teams},
            (Self::Board {snapshot},M::BoardCreate {settings})=>&snapshot.settings == settings && project_decimal(&snapshot.id),
            (Self::Board {snapshot},M::BoardEdit {expected,settings})=>snapshot.id == expected.id && &snapshot.settings == settings,
            (Self::DeletedBoard {snapshot},M::BoardDelete {expected})=>snapshot == expected,
            (Self::List {board_id,snapshot},M::ListCreate {board,kind})=>board_id == &board.id && &snapshot.kind == kind && project_decimal(&snapshot.id),
            (Self::List {board_id,snapshot},M::ListEdit {board,expected,settings})=>board_id == &board.id && snapshot.id == expected.id && snapshot.kind == expected.kind && &snapshot.settings == settings,
            (Self::DeletedList {board_id,snapshot},M::ListDelete {board,expected})=>board_id == &board.id && snapshot == expected,
            _=>false,
        }
    }
}

pub fn copied_project_fields_match(source: &[ForgeProjectLifecycleField], target: &[ForgeProjectLifecycleField]) -> bool {
    fn equivalent(a: &ForgeProjectLifecycleField, b: &ForgeProjectLifecycleField) -> bool {
        a.name() == b.name() && match (a,b) {
            (ForgeProjectLifecycleField::Native {data_type:a,..}, ForgeProjectLifecycleField::Native {data_type:b,..}) => a == b,
            (ForgeProjectLifecycleField::Custom {field:a,..}, ForgeProjectLifecycleField::Custom {field:b,..}) => match (&a.kind,&b.kind) {
                (crate::ForgeProjectFieldKind::SingleSelect {options:a}, crate::ForgeProjectFieldKind::SingleSelect {options:b}) => a.iter().map(|v| &v.name).eq(b.iter().map(|v| &v.name)),
                (crate::ForgeProjectFieldKind::Iteration {iterations:a}, crate::ForgeProjectFieldKind::Iteration {iterations:b}) => a.iter().map(|v| &v.name).eq(b.iter().map(|v| &v.name)),
                (a,b) => a == b,
            },
            _ => false,
        }
    }
    source.len() == target.len() && source.iter().all(|a| target.iter().filter(|b| equivalent(a,b)).count() == 1)
}
pub fn copied_project_items_match(source: &[ForgeProjectItemSnapshot], target: &[ForgeProjectItemSnapshot], include_drafts: bool) -> bool {
    let drafts = || source.iter().filter_map(|v| match &v.content {ForgeProjectItemContent::Draft {title,body,..} if include_drafts=>Some((title,body)),_=>None});
    if target.iter().any(|v| !matches!(v.content,ForgeProjectItemContent::Draft {..})) {return false;}
    let copied = || target.iter().filter_map(|v| match &v.content {ForgeProjectItemContent::Draft {title,body,..}=>Some((title,body)),_=>None});
    drafts().count() == target.len() && drafts().all(|value| drafts().filter(|v| *v == value).count() == copied().filter(|v| *v == value).count())
}

pub fn valid_project_item_fields(fields: &[ForgeProjectFieldValue]) -> bool {
    fields.len() <= 100 && fields.iter().enumerate().all(|(i,v)| project_id(&v.field_id) && !fields[..i].iter().any(|old| old.field_id == v.field_id) && match &v.value {ForgeProjectValue::Text(v)=>project_text(v,65536,true),ForgeProjectValue::Number(v)=>v.len() <= 128 && v.parse::<f64>().is_ok_and(f64::is_finite),ForgeProjectValue::Date(v)=>crate::valid_board_date(v),ForgeProjectValue::SingleSelect(v) | ForgeProjectValue::Iteration(v)=>project_id(v)})
}
fn normalized_draft_fields<'a>(item: &'a ForgeProjectItemSnapshot, fields: &'a [ForgeProjectLifecycleField]) -> Option<Vec<(&'a str,&'static str,&'a str)>> {
    let mut values = Vec::with_capacity(item.fields.len());
    for value in &item.fields {
        let field = fields.iter().find(|field| field.id() == value.field_id)?;
        let (kind,value) = match &value.value {
            ForgeProjectValue::Text(v)=>("text",v.as_str()),ForgeProjectValue::Number(v)=>("number",v.as_str()),ForgeProjectValue::Date(v)=>("date",v.as_str()),
            ForgeProjectValue::SingleSelect(v)=>{let crate::ForgeProjectFieldKind::SingleSelect {options} = &field.custom()?.kind else {return None;}; ("single_select",options.iter().find(|option| option.id == *v)?.name.as_str())},
            ForgeProjectValue::Iteration(v)=>{let crate::ForgeProjectFieldKind::Iteration {iterations} = &field.custom()?.kind else {return None;}; ("iteration",iterations.iter().find(|iteration| iteration.id == *v)?.name.as_str())},
        };
        values.push((field.name(),kind,value));
    }
    values.sort_unstable(); Some(values)
}
pub fn copied_project_item_values_match(source: &[ForgeProjectItemSnapshot], target: &[ForgeProjectItemSnapshot], include_drafts: bool, source_fields: &[ForgeProjectLifecycleField], target_fields: &[ForgeProjectLifecycleField]) -> bool {
    fn normalized<'a>(items: &'a [ForgeProjectItemSnapshot], fields: &'a [ForgeProjectLifecycleField], include: bool) -> Option<Vec<(&'a str,&'a str,Vec<(&'a str,&'static str,&'a str)>)>> {
        let mut values = Vec::new();
        for item in items {if let ForgeProjectItemContent::Draft {title,body,..} = &item.content {if include {values.push((title.as_str(),body.as_str(),normalized_draft_fields(item,fields)?));}}}
        values.sort_unstable(); Some(values)
    }
    match (normalized(source,source_fields,include_drafts),normalized(target,target_fields,true)) {(Some(source),Some(target))=>source == target,_=>false}
}

pub fn valid_project_native_fields(fields: &[ForgeProjectNativeFieldValue]) -> bool {
    fields.len() <= 100 && fields.iter().enumerate().all(|(i,v)| project_id(&v.field_id) && !fields[..i].iter().any(|old| old.field_id == v.field_id) && v.nodes.len() <= 100 && v.nodes.iter().all(|v| project_id(&v.id) && project_text(&v.name,65536,true)))
}
pub fn copied_project_native_values_match(source: &[ForgeProjectItemSnapshot], target: &[ForgeProjectItemSnapshot], include_drafts: bool, source_fields: &[ForgeProjectLifecycleField], target_fields: &[ForgeProjectLifecycleField]) -> bool {
    fn normalized<'a>(items: &'a [ForgeProjectItemSnapshot], fields: &'a [ForgeProjectLifecycleField], include: bool) -> Option<Vec<(&'a str,&'a str,Vec<(&'a str,ForgeProjectNativeFieldKind,Vec<(&'a str,&'a str)>)>)>> {
        let mut items_values = Vec::new();
        for item in items {
            if let ForgeProjectItemContent::Draft {title,body,..} = &item.content {
                if !include {continue;}
                let mut values = Vec::with_capacity(item.native_fields.len());
                for value in &item.native_fields {let field = fields.iter().find(|field| field.id() == value.field_id)?; let mut nodes = value.nodes.iter().map(|v| (v.id.as_str(),v.name.as_str())).collect::<Vec<_>>(); nodes.sort_unstable(); values.push((field.name(),value.kind,nodes));}
                values.sort_unstable(); items_values.push((title.as_str(),body.as_str(),values));
            }
        }
        items_values.sort_unstable(); Some(items_values)
    }
    match (normalized(source,source_fields,include_drafts),normalized(target,target_fields,true)) {(Some(source),Some(target))=>source == target,_=>false}
}

fn project_optional_value_eq(a: Option<&ForgeProjectValue>, b: Option<&ForgeProjectValue>) -> bool {
    match (a,b) {
        (Some(ForgeProjectValue::Number(a)),Some(ForgeProjectValue::Number(b)))=>a.parse::<serde_json::Number>().ok().zip(b.parse::<serde_json::Number>().ok()).is_some_and(|(a,b)| a == b || a.as_f64().zip(b.as_f64()).is_some_and(|(a,b)| a.abs() <= 9_007_199_254_740_991.0 && b.abs() <= 9_007_199_254_740_991.0 && a == b)),
        _=>a == b,
    }
}
pub fn valid_project_item_field_value(field: &ForgeProjectLifecycleField, value: Option<&ForgeProjectValue>) -> bool {
    let Some(field) = field.custom() else {return false;};
    let Some(value) = value else {return true;};
    match (&field.kind,value) {
        (crate::ForgeProjectFieldKind::Text,ForgeProjectValue::Text(v))=>project_text(v,65536,true),
        (crate::ForgeProjectFieldKind::Number,ForgeProjectValue::Number(v))=>v.len() <= 128 && v.parse::<serde_json::Number>().is_ok() && v.parse::<f64>().is_ok_and(f64::is_finite),
        (crate::ForgeProjectFieldKind::Date,ForgeProjectValue::Date(v))=>crate::valid_board_date(v),
        (crate::ForgeProjectFieldKind::SingleSelect {options},ForgeProjectValue::SingleSelect(v)) | (crate::ForgeProjectFieldKind::Iteration {iterations:options},ForgeProjectValue::Iteration(v))=>options.iter().any(|option| &option.id == v),
        _=>false,
    }
}
