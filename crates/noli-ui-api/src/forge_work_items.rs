//! GitLab work items are namespace-scoped, not generic project issues.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::ForgeResourceHandle;

/// Stable namespace identity plus its observed path. The adapter revalidates both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeWorkItemScope {
    Project { project_id: String, full_path: String },
    Group { group_id: String, full_path: String },
}
impl ForgeWorkItemScope {
    pub fn path(&self) -> &str { match self { Self::Project {full_path,..} | Self::Group {full_path,..} => full_path } }
    pub fn id(&self) -> &str { match self { Self::Project {project_id,..} => project_id, Self::Group {group_id,..} => group_id } }
    pub fn validate(&self) -> Result<(), &'static str> {
        if !decimal(self.id()) || self.path().is_empty() || self.path().len() > 1024
            || self.path().split('/').any(|part| part.is_empty() || matches!(part,"."|".."))
            || self.path().chars().any(|ch| ch.is_control() || matches!(ch,'?'|'#'|'\\')) {
            return Err("Select an explicit stable project or group namespace and its full path.");
        }
        Ok(())
    }
}
fn decimal(value: &str) -> bool { !value.is_empty() && value.len() <= 40 && !value.starts_with('0') && value.bytes().all(|b| b.is_ascii_digit()) }
pub fn work_item_gid(value: &str, model: &str) -> bool { value.strip_prefix("gid://gitlab/").and_then(|v|v.strip_prefix(model)).and_then(|v|v.strip_prefix('/')).is_some_and(decimal) }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWorkItemRef {
    pub id: String,
    pub iid: String,
    pub title: String,
    pub namespace_path: String,
    pub type_id: String,
    pub web_url: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWorkItemType {
    pub id: String,
    pub name: String,
    /// Native widget names. Unknown widgets remain explicit, not generic JSON fields.
    pub widgets: Vec<String>,
    pub allowed_parent_types: Vec<String>,
    pub allowed_child_types: Vec<String>,
    pub hierarchy_types_complete: bool,
    pub allowed_statuses: Vec<ForgeWorkItemStatus>,
    pub can_create: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWorkItemStatus { pub id: String, pub name: String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWorkItemPermissions {
    pub update: bool,
    pub delete: bool,
    pub set_metadata: bool,
    pub admin_parent_link: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ForgeWorkItemHealth { OnTrack, NeedsAttention, AtRisk }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "widget", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeWorkItemWidget {
    Description { description: String },
    Assignees { ids: Vec<String>, complete: bool },
    Labels { ids: Vec<String>, complete: bool },
    Milestone { id: Option<String> },
    Iteration { id: Option<String> },
    Weight { weight: Option<u32> },
    HealthStatus { health_status: Option<ForgeWorkItemHealth> },
    Progress { current_value: Option<i32>, start_value: Option<i32>, end_value: Option<i32> },
    StartAndDueDate { start_date: Option<String>, due_date: Option<String>, is_fixed: bool },
    Color { color: Option<String> },
    Hierarchy { parent: Option<ForgeWorkItemRef>, has_children: bool },
    Status { id: Option<String> },
    /// Visible but not writable through this contract.
    Unsupported { native_type: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWorkItem {
    pub handle: ForgeResourceHandle,
    pub scope: ForgeWorkItemScope,
    pub item: ForgeWorkItemRef,
    pub author_id: Option<String>,
    pub work_item_type: ForgeWorkItemType,
    pub confidential: bool,
    pub state: String,
    pub updated_at: String,
    pub lock_version: u64,
    pub permissions: ForgeWorkItemPermissions,
    pub widgets: Vec<ForgeWorkItemWidget>,
}
/// Missing widget means unchanged. Nullable widget values explicitly clear that field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "widget", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeWorkItemWidgetInput {
    Description { description: String },
    Assignees { ids: Vec<String> },
    Labels { add: Vec<String>, remove: Vec<String> },
    Milestone { id: Option<String> },
    Iteration { id: Option<String> },
    Weight { weight: Option<u32> },
    HealthStatus { health_status: Option<ForgeWorkItemHealth> },
    Progress { current_value: i32, start_value: Option<i32>, end_value: Option<i32> },
    StartAndDueDate { start_date: Option<String>, due_date: Option<String>, is_fixed: bool },
    Color { color: String },
    Status { id: String },
    /// Parent null detaches. Children are added with the native hierarchy widget.
    Hierarchy { parent: Option<String>, children: Vec<String> },
}
impl ForgeWorkItemWidgetInput {
    pub fn native_type(&self) -> &'static str { match self {
        Self::Description {..} => "DESCRIPTION", Self::Assignees {..} => "ASSIGNEES", Self::Labels {..} => "LABELS",
        Self::Milestone {..} => "MILESTONE", Self::Iteration {..} => "ITERATION", Self::Weight {..} => "WEIGHT",
        Self::HealthStatus {..} => "HEALTH_STATUS", Self::Progress {..} => "PROGRESS", Self::StartAndDueDate {..} => "START_AND_DUE_DATE",
        Self::Color {..} => "COLOR", Self::Hierarchy {..} => "HIERARCHY",
        Self::Status {..} => "STATUS",
    } }
    fn validate(&self) -> Result<(), &'static str> {
        let ids = |values: &[String], model: &str| values.len() <= 100 && values.iter().enumerate().all(|(i,v)| work_item_gid(v,model) && !values[..i].contains(v));
        let nullable = |id: &Option<String>, model: &str| id.as_ref().is_none_or(|id| work_item_gid(id,model));
        let date = |date: &Option<String>| date.as_ref().is_none_or(|s| crate::valid_board_date(s));
        let valid = match self {
            Self::Description {description} => description.len() <= 128*1024 && !description.contains('\0') && !description.contains("noli-op:"),
            Self::Assignees {ids: values} => ids(values,"User"),
            Self::Labels {add,remove} => ids(add,"Label") && ids(remove,"Label") && !add.iter().any(|v| remove.contains(v)),
            Self::Milestone {id} => nullable(id,"Milestone"), Self::Iteration {id} => nullable(id,"Iteration"),
            Self::Weight {weight} => weight.is_none_or(|v| v <= i32::MAX as u32),
            Self::HealthStatus {..} | Self::Progress {..} => true,
            Self::StartAndDueDate {start_date,due_date,..} => date(start_date) && date(due_date) && match (start_date,due_date) { (Some(a),Some(b)) => a<=b, _ => true },
            Self::Color {color} => color.len()==7 && color.starts_with('#') && color[1..].bytes().all(|b| b.is_ascii_hexdigit()),
            Self::Status {id} => id.starts_with("gid://gitlab/WorkItems::Statuses::") && id.len()<=2048 && !id.chars().any(char::is_control),
            Self::Hierarchy {parent,children} => nullable(parent,"WorkItem") && ids(children,"WorkItem"),
        };
        if valid { Ok(()) } else { Err("Invalid or unbounded typed work-item widget input.") }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgeWorkItemFields {
    pub title: Option<String>,
    pub confidential: Option<bool>,
    pub closed: Option<bool>,
    #[serde(default)]
    pub widgets: Vec<ForgeWorkItemWidgetInput>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeWorkItemMutation {
    Create { scope: ForgeWorkItemScope, type_id: String, title: String, fields: ForgeWorkItemFields },
    Update { scope: ForgeWorkItemScope, fields: ForgeWorkItemFields },
    Delete { scope: ForgeWorkItemScope, confirmed: bool },
}
impl ForgeWorkItemMutation {
    pub fn scope(&self) -> &ForgeWorkItemScope { match self { Self::Create {scope,..} | Self::Update {scope,..} | Self::Delete {scope,..} => scope } }
    pub fn validate(&self) -> Result<(), &'static str> {
        self.scope().validate()?;
        let fields = match self {
            Self::Create {type_id,title,fields,..} => {
                if !work_item_gid(type_id,"WorkItems::Type") || !valid_title(title) || fields.title.is_some() || fields.closed.is_some()
                    || fields.widgets.iter().any(|w| matches!(w,ForgeWorkItemWidgetInput::Progress {..}) || matches!(w,ForgeWorkItemWidgetInput::Hierarchy {children,..} if !children.is_empty())) {
                    return Err("Creation requires an available native type, title and create-supported widgets.");
                }
                fields
            },
            Self::Update {fields,..} => fields,
            Self::Delete {confirmed,..} => return if *confirmed {Ok(())} else {Err("Work-item deletion requires explicit confirmation and destructive approval.")},
        };
        if fields.title.as_ref().is_some_and(|title| !valid_title(title)) || fields.widgets.len() > 16
            || matches!(self,Self::Update {..}) && fields.title.is_none() && fields.confidential.is_none() && fields.closed.is_none() && fields.widgets.is_empty() {
            return Err("Provide a bounded non-empty work-item edit.");
        }
        for (i,widget) in fields.widgets.iter().enumerate() {
            widget.validate()?;
            if fields.widgets[..i].iter().any(|w| w.native_type()==widget.native_type()) { return Err("Each work-item widget can appear only once."); }
        }
        Ok(())
    }
}
fn valid_title(title: &str) -> bool { !title.trim().is_empty() && title.len()<=1024 && !title.contains('\0') && !title.contains("noli-op:") }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeWorkItemsRead {
    Types { scope: ForgeWorkItemScope, after: Option<String> },
    List { scope: ForgeWorkItemScope, after: Option<String>, search: Option<String>, type_ids: Vec<String> },
    Read { scope: ForgeWorkItemScope, iid: String },
    Children { scope: ForgeWorkItemScope, iid: String, after: Option<String> },
}
impl ForgeWorkItemsRead {
    pub fn scope(&self) -> &ForgeWorkItemScope { match self { Self::Types {scope,..} | Self::List {scope,..} | Self::Read {scope,..} | Self::Children {scope,..} => scope } }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeWorkItemsData {
    Types { scope: ForgeWorkItemScope, creation_target: ForgeResourceHandle, can_create: bool, can_set_metadata: bool, types: Vec<ForgeWorkItemType>, next: Option<String> },
    List { items: Vec<ForgeWorkItem>, next: Option<String> },
    Item { item: ForgeWorkItem },
    Children { parent: ForgeResourceHandle, items: Vec<ForgeWorkItemRef>, next: Option<String> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForgeWorkItemEvidence {
    Present { item: ForgeWorkItem, linked_children: Vec<String> },
    /// A missing item is never enough to distinguish deletion from permission loss.
    Deleted { id: String, scope: ForgeWorkItemScope, operation_id: String },
}
const GITLAB_STRIP: [char; 7]=[' ','\t','\n','\u{0B}','\u{0C}','\r','\0'];
pub fn work_item_title_matches(actual:&str,desired:&str)->bool {actual==desired || actual==desired.trim_matches(GITLAB_STRIP)}
pub fn work_item_fields_match(item: &ForgeWorkItem, fields: &ForgeWorkItemFields, create: bool, op: &crate::ForgeMutationIdentity) -> bool {
    if fields.title.as_ref().is_some_and(|v|!work_item_title_matches(&item.item.title,v)) || fields.confidential.is_some_and(|v|v!=item.confidential)
        || fields.closed.is_some_and(|closed|item.state!=if closed {"CLOSED"} else {"OPEN"}) { return false; }
    fields.widgets.iter().all(|desired| item.widgets.iter().any(|observed|match (desired,observed) {
        (ForgeWorkItemWidgetInput::Description {description},ForgeWorkItemWidget::Description {description:actual}) => if create { *actual==format!("{description}\n\n<!-- noli-op:{}:{} -->",op.operation_id,op.payload_digest) } else { actual==description || actual==description.trim_end_matches(GITLAB_STRIP) },
        (ForgeWorkItemWidgetInput::Assignees {ids},ForgeWorkItemWidget::Assignees {ids:actual,complete:true}) => same_set(ids,actual),
        (ForgeWorkItemWidgetInput::Labels {add,remove},ForgeWorkItemWidget::Labels {ids,complete:true}) => add.iter().all(|id|ids.contains(id)) && remove.iter().all(|id|!ids.contains(id)),
        (ForgeWorkItemWidgetInput::Milestone {id},ForgeWorkItemWidget::Milestone {id:actual}) | (ForgeWorkItemWidgetInput::Iteration {id},ForgeWorkItemWidget::Iteration {id:actual}) => id==actual,
        (ForgeWorkItemWidgetInput::Weight {weight},ForgeWorkItemWidget::Weight {weight:actual}) => weight==actual,
        (ForgeWorkItemWidgetInput::HealthStatus {health_status},ForgeWorkItemWidget::HealthStatus {health_status:actual}) => health_status==actual,
        (ForgeWorkItemWidgetInput::Progress {current_value,start_value,end_value},ForgeWorkItemWidget::Progress {current_value:current,start_value:start,end_value:end}) => Some(*current_value)==*current && start_value.is_none_or(|v|Some(v)==*start) && end_value.is_none_or(|v|Some(v)==*end),
        (ForgeWorkItemWidgetInput::StartAndDueDate {start_date,due_date,is_fixed},ForgeWorkItemWidget::StartAndDueDate {start_date:start,due_date:end,is_fixed:fixed}) => start_date==start && due_date==end && is_fixed==fixed,
        (ForgeWorkItemWidgetInput::Color {color},ForgeWorkItemWidget::Color {color:actual}) => actual.as_ref().is_some_and(|actual|color.eq_ignore_ascii_case(actual)),
        (ForgeWorkItemWidgetInput::Status {id},ForgeWorkItemWidget::Status {id:actual}) => actual.as_ref()==Some(id),
        (ForgeWorkItemWidgetInput::Hierarchy {parent,..},ForgeWorkItemWidget::Hierarchy {parent:actual,..}) => parent.as_deref()==actual.as_ref().map(|v|v.id.as_str()),
        _=>false,
    }))
}
fn same_set(a:&[String],b:&[String])->bool { a.len()==b.len() && a.iter().all(|v|b.contains(v)) }
impl ForgeWorkItemEvidence {
    pub fn matches(&self, mutation: &ForgeWorkItemMutation, identity: &crate::ForgeMutationIdentity) -> bool {
        match (mutation,self) {
            (ForgeWorkItemMutation::Delete {scope,confirmed:true}, Self::Deleted {id,scope:actual,operation_id}) => scope==actual
                && operation_id==&identity.operation_id && matches!(&identity.target.resource,crate::ForgeResourceId::Gitlab {id:native,..} if *id==format!("gid://gitlab/WorkItem/{native}")),
            (ForgeWorkItemMutation::Create {scope,type_id,title,fields},Self::Present {item,linked_children}) => scope==&item.scope && work_item_title_matches(&item.item.title,title)
                && *type_id==item.item.type_id && item.handle.kind==crate::ForgeResourceKind::WorkItem && item.handle.validate_for(&identity.context).is_ok()
                && item.author_id.as_deref()==Some(format!("gid://gitlab/User/{}",identity.actor.user_id).as_str()) && linked_children.is_empty()
                && item.widgets.iter().any(|w|matches!(w,ForgeWorkItemWidget::Description {description} if description.contains(&format!("<!-- noli-op:{}:{} -->",identity.operation_id,identity.payload_digest))))
                && work_item_fields_match(item,fields,true,identity),
            (ForgeWorkItemMutation::Update {scope,fields},Self::Present {item,linked_children}) => scope==&item.scope && item.handle.same_resource(&identity.target)
                && item.handle.validate_for(&identity.context).is_ok() && work_item_fields_match(item,fields,false,identity)
                && fields.widgets.iter().filter_map(|w|if let ForgeWorkItemWidgetInput::Hierarchy {children,..}=w {Some(children)} else {None})
                    .all(|children|same_set(children,linked_children)),
            _=>false,
        }
    }
}
