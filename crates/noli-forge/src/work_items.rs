//! GitLab GraphQL work items. Scope and native widget capabilities are re-read before send.
use std::collections::HashSet;
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, mutations::{self, Reconciliation}, transport::{ApiRequest, ApiResponse, ForgeRequester}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
const PAGE_SIZE: usize = 20;
const MAX_SCAN_PAGES: usize = 50;
const TYPE_FIELDS: &str = "id name canUserCreateItems widgetDefinitions { type ... on WorkItemWidgetDefinitionStatus { allowedStatuses { id name } } ... on WorkItemWidgetDefinitionHierarchy { allowedParentTypes(first:100) { nodes { id } pageInfo { hasNextPage } } allowedChildTypes(first:100) { nodes { id } pageInfo { hasNextPage } } } }";
const REF_FIELDS: &str = "id iid title webUrl namespace { fullPath } workItemType { id }";
const WIDGET_FIELDS: &str = "widgets { type ... on WorkItemWidgetDescription { description } ... on WorkItemWidgetAssignees { assignees(first:100) { nodes { id } pageInfo { hasNextPage } } } ... on WorkItemWidgetLabels { labels(first:100) { nodes { id } pageInfo { hasNextPage } } } ... on WorkItemWidgetMilestone { milestone { id } } ... on WorkItemWidgetIteration { iteration { id } } ... on WorkItemWidgetWeight { weight } ... on WorkItemWidgetHealthStatus { healthStatus } ... on WorkItemWidgetProgress { currentValue startValue endValue } ... on WorkItemWidgetStartAndDueDate { startDate dueDate isFixed } ... on WorkItemWidgetColor { color } ... on WorkItemWidgetStatus { status { id } } ... on WorkItemWidgetHierarchy { hasChildren parent { id iid title webUrl namespace { fullPath } workItemType { id } } } }";
fn input(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn malformed(message: &str) -> ForgeError { ForgeError::Failed(message.into()) }
fn conflict(message: &str) -> ForgeError { ForgeError::Conflict(message.into()) }
fn unsupported(message: &str) -> ForgeError { ForgeError::Unsupported(message.into()) }
fn denied() -> ForgeError { ForgeError::PermissionDenied("The selected actor cannot perform this work-item change.".into()) }
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> { value[key].as_str().ok_or_else(|| malformed("Incomplete native work-item text field.")) }
fn boolean(value: &Value, key: &str) -> Result<bool> { value[key].as_bool().ok_or_else(|| malformed("Missing native work-item permission or boolean field.")) }
fn array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> { value[key].as_array().map(Vec::as_slice).ok_or_else(|| malformed("Incomplete native work-item connection.")) }
fn nullable_text(value: &Value, key: &str) -> Result<Option<String>> { match value.get(key) { Some(Value::Null) => Ok(None), Some(Value::String(v)) => Ok(Some(v.clone())), _ => Err(malformed("Missing nullable work-item field.")) } }
fn nullable_i32(value: &Value, key: &str) -> Result<Option<i32>> { match value.get(key) { Some(Value::Null) => Ok(None), Some(v) => v.as_i64().and_then(|v| i32::try_from(v).ok()).map(Some).ok_or_else(|| malformed("Invalid work-item numeric field.")), _ => Err(malformed("Missing work-item numeric field.")) } }
fn cursor(value: &Option<String>) -> Result<()> {
    if value.as_ref().is_some_and(|v| v.is_empty() || v.len()>2048 || v.chars().any(char::is_control)) { return Err(input("Use a bounded provider continuation cursor.")); }
    Ok(())
}
fn next(connection: &Value, previous: &Option<String>) -> Result<Option<String>> {
    if !boolean(&connection["pageInfo"],"hasNextPage")? { return Ok(None); }
    let token = text(&connection["pageInfo"],"endCursor")?.to_owned();
    let result = Some(token);
    cursor(&result)?;
    if &result == previous { return Err(malformed("The work-item connection repeated its cursor.")); }
    Ok(result)
}
fn gid<'a>(value: &'a str, model: &str) -> Result<&'a str> {
    if !work_item_gid(value,model) { return Err(malformed("Unexpected GitLab global identity.")); }
    Ok(value)
}
fn node_ids(connection: &Value, model: &str) -> Result<(Vec<String>, bool)> {
    let nodes = array(connection,"nodes")?;
    if nodes.len()>100 { return Err(malformed("Work-item widget exceeds its connection bound.")); }
    let mut seen = HashSet::new();
    let values = nodes.iter().map(|node| {
        let id = gid(text(node,"id")?,model)?.to_owned();
        if !seen.insert(id.clone()) { return Err(malformed("Duplicate native connection identity.")); }
        Ok(id)
    }).collect::<Result<Vec<_>>>()?;
    Ok((values,!boolean(&connection["pageInfo"],"hasNextPage")?))
}
fn item_fields() -> String { format!("{REF_FIELDS} project {{ id fullPath }} namespace {{ id fullPath }} confidential state updatedAt lockVersion author {{ id }} userPermissions {{ updateWorkItem deleteWorkItem setWorkItemMetadata adminParentLink }} workItemType {{ {TYPE_FIELDS} }} {WIDGET_FIELDS}") }
async fn query(client: &(impl ForgeRequester + ?Sized), document: &str, variables: Value, cancel: &CancellationToken) -> Result<Value> {
    let mut request = ApiRequest::graphql_query(document,variables,2000)?;
    request.max_bytes = 4*1024*1024;
    let response=client.request(request,cancel).await?;
    let value:Value=tokio::task::spawn_blocking(move||response.json()).await.map_err(|_|malformed("Native work-item decoding worker stopped."))??;
    if value.get("errors").is_some_and(|errors| !errors.is_null() && errors.as_array().is_none_or(|a| !a.is_empty())) {
        return Err(unsupported("The deployment did not return the complete typed work-item schema. Generic issue data is not a substitute."));
    }
    Ok(value)
}
/// Project scope is exactly the selected repository. Group scope must contain it.
/// The account transport remains the only credential source for both scopes.
async fn scope(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, selected: &ForgeWorkItemScope, cancel: &CancellationToken) -> Result<ForgeResourceHandle> {
    selected.validate().map_err(input)?;
    if context.repository.origin!=client.origin().id || context.origin_revision!=client.origin().revision || context.ca_policy!=client.origin().ca_policy {return Err(conflict("Work-item deployment or trust policy changed."));}
    if client.origin().provider != ForgeKind::Gitlab { return Err(unsupported("Typed namespace work items require GitLab; GitHub issues are not work-item support.")); }
    let StableRepositoryId::Gitlab {project_id} = &context.repository.id else { return Err(input("Select a GitLab repository account.")); };
    let project: Value = client.request(ApiRequest::get(format!("projects/{project_id}")),cancel).await?.json()?;
    let observed_id = project["id"].as_u64().map(|n| n.to_string()).or_else(||project["id"].as_str().map(str::to_owned));
    if observed_id.as_deref()!=Some(project_id) { return Err(conflict("Selected project identity changed.")); }
    let path = text(&project,"path_with_namespace")?;
    match selected {
        ForgeWorkItemScope::Project {project_id: selected,full_path} if selected==project_id && full_path==path => {},
        ForgeWorkItemScope::Group {group_id,full_path} => {
            let namespace = text(&project["namespace"],"full_path")?;
            if namespace != full_path && !namespace.strip_prefix(full_path).is_some_and(|rest| rest.starts_with('/')) { return Err(input("Group work-item scope must contain the selected repository.")); }
            let group: Value = client.request(ApiRequest::get(format!("groups/{group_id}")),cancel).await?.json()?;
            let id = group["id"].as_u64().map(|n|n.to_string()).or_else(||group["id"].as_str().map(str::to_owned));
            if id.as_deref()!=Some(group_id) || text(&group,"full_path")?!=full_path { return Err(conflict("The exact group namespace changed.")); }
        },
        _ => return Err(conflict("The explicit project scope differs from the selected repository.")),
    }
    let handle = crate::resources::resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::Repository,
        ForgeResourceId::Gitlab {id:project_id.clone(),number:None},text(&project,"web_url")?.into())?;
    crate::resources::validate_handle(client.origin(),context,&handle)?;
    Ok(handle)
}
fn parse_type(value: &Value) -> Result<ForgeWorkItemType> {
    let id = gid(text(value,"id")?,"WorkItems::Type")?.to_owned();
    let definitions = array(value,"widgetDefinitions")?;
    if definitions.len()>64 { return Err(malformed("Work-item widget definitions exceed their bound.")); }
    let mut widgets = Vec::with_capacity(definitions.len());
    let (mut parents,mut children,mut complete) = (Vec::new(),Vec::new(),true);
    let mut statuses=Vec::new();
    for definition in definitions {
        let widget = text(definition,"type")?.to_owned();
        if widgets.contains(&widget) { return Err(malformed("Duplicate work-item widget definition.")); }
        if widget=="HIERARCHY" {
            let (p,pc)=node_ids(&definition["allowedParentTypes"],"WorkItems::Type")?;
            let (c,cc)=node_ids(&definition["allowedChildTypes"],"WorkItems::Type")?;
            parents=p; children=c; complete=pc&&cc;
        }
        if widget=="STATUS" {
            for status in array(definition,"allowedStatuses")? {
                let id=text(status,"id")?;
                if statuses.len()>=100 || statuses.iter().any(|s:&ForgeWorkItemStatus|s.id==id) { return Err(malformed("Invalid or unbounded native work-item statuses.")); }
                statuses.push(ForgeWorkItemStatus {id:id.into(),name:text(status,"name")?.into()});
            }
        }
        widgets.push(widget);
    }
    Ok(ForgeWorkItemType {id,name:text(value,"name")?.into(),widgets,allowed_parent_types:parents,allowed_child_types:children,hierarchy_types_complete:complete,allowed_statuses:statuses,can_create:boolean(value,"canUserCreateItems")?})
}
fn parse_ref(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, value: &Value) -> Result<ForgeWorkItemRef> {
    let id = gid(text(value,"id")?,"WorkItem")?;
    let iid = text(value,"iid")?;
    let native_id = id.strip_prefix("gid://gitlab/WorkItem/").ok_or_else(||malformed("Invalid work-item native ID."))?;
    let web = text(value,"webUrl")?;
    let handle = crate::resources::resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::WorkItem,
        ForgeResourceId::Gitlab {id:native_id.into(),number:Some(iid.into())},web.into())?;
    crate::resources::validate_handle(client.origin(),context,&handle)?;
    Ok(ForgeWorkItemRef {id:id.into(),iid:iid.into(),title:text(value,"title")?.into(),namespace_path:text(&value["namespace"],"fullPath")?.into(),
        type_id:gid(text(&value["workItemType"],"id")?,"WorkItems::Type")?.into(),web_url:web.into()})
}
fn parse_item(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, selected: &ForgeWorkItemScope, value: &Value) -> Result<ForgeWorkItem> {
    let item = parse_ref(client,context,value)?;
    if item.namespace_path!=selected.path() { return Err(conflict("Work item is not owned by the explicitly selected namespace.")); }
    let native = item.id.strip_prefix("gid://gitlab/WorkItem/").ok_or_else(||malformed("Invalid work-item ID."))?;
    let handle = crate::resources::resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::WorkItem,
        ForgeResourceId::Gitlab {id:native.into(),number:Some(item.iid.clone())},item.web_url.clone())?;
    let permissions = &value["userPermissions"];
    let mut widgets = Vec::new();
    let mut seen = HashSet::new();
    for widget in array(value,"widgets")? {
        let native = text(widget,"type")?;
        if !seen.insert(native) || seen.len()>64 { return Err(malformed("Duplicate or unbounded work-item widgets.")); }
        let parsed = match native {
            "DESCRIPTION" => ForgeWorkItemWidget::Description {description:nullable_text(widget,"description")?.unwrap_or_default()},
            "ASSIGNEES" => { let (ids,complete)=node_ids(&widget["assignees"],"User")?; ForgeWorkItemWidget::Assignees {ids,complete} },
            "LABELS" => { let (ids,complete)=node_ids(&widget["labels"],"Label")?; ForgeWorkItemWidget::Labels {ids,complete} },
            "MILESTONE" => ForgeWorkItemWidget::Milestone {id:optional_id(&widget["milestone"],"Milestone")?},
            "ITERATION" => ForgeWorkItemWidget::Iteration {id:optional_id(&widget["iteration"],"Iteration")?},
            "WEIGHT" => ForgeWorkItemWidget::Weight {weight:nullable_i32(widget,"weight")?.map(|v| u32::try_from(v).map_err(|_|malformed("Negative work-item weight."))).transpose()?},
            "HEALTH_STATUS" => ForgeWorkItemWidget::HealthStatus {health_status:serde_json::from_value(widget["healthStatus"].clone()).map_err(|_|malformed("Invalid work-item health status."))?},
            "PROGRESS" => ForgeWorkItemWidget::Progress {current_value:nullable_i32(widget,"currentValue")?,start_value:nullable_i32(widget,"startValue")?,end_value:nullable_i32(widget,"endValue")?},
            "START_AND_DUE_DATE" => ForgeWorkItemWidget::StartAndDueDate {start_date:nullable_text(widget,"startDate")?,due_date:nullable_text(widget,"dueDate")?,is_fixed:boolean(widget,"isFixed")?},
            "COLOR" => ForgeWorkItemWidget::Color {color:nullable_text(widget,"color")?},
            "STATUS" => ForgeWorkItemWidget::Status {id:if widget["status"].is_null() {None} else {Some(text(&widget["status"],"id")?.into())}},
            "HIERARCHY" => ForgeWorkItemWidget::Hierarchy {parent:if widget["parent"].is_null() {None} else {Some(parse_ref(client,context,&widget["parent"])?)},has_children:boolean(widget,"hasChildren")?},
            _ => ForgeWorkItemWidget::Unsupported {native_type:native.into()},
        };
        widgets.push(parsed);
    }
    Ok(ForgeWorkItem {handle,scope:selected.clone(),item,author_id:optional_id(&value["author"],"User")?,work_item_type:parse_type(&value["workItemType"])?,confidential:boolean(value,"confidential")?,state:text(value,"state")?.into(),
        updated_at:text(value,"updatedAt")?.into(),lock_version:value["lockVersion"].as_u64().ok_or_else(||malformed("Missing work-item lock version."))?,
        permissions:ForgeWorkItemPermissions {update:boolean(permissions,"updateWorkItem")?,delete:boolean(permissions,"deleteWorkItem")?,set_metadata:boolean(permissions,"setWorkItemMetadata")?,admin_parent_link:boolean(permissions,"adminParentLink")?},widgets})
}
fn optional_id(value: &Value, model: &str) -> Result<Option<String>> { if value.is_null() {Ok(None)} else {Ok(Some(gid(text(value,"id")?,model)?.into()))} }
async fn current(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, selected: &ForgeWorkItemScope, iid: &str, cancel: &CancellationToken) -> Result<ForgeWorkItem> {
    if !work_item_gid(&format!("gid://gitlab/WorkItem/{iid}"),"WorkItem") { return Err(input("Select a positive native work-item IID.")); }
    let document=format!("query NoliWorkItem($path:ID!,$iid:String!) {{ namespace(fullPath:$path) {{ fullPath workItem(iid:$iid) {{ {} }} }} }}",item_fields());
    let value=query(client,&document,json!({"path":selected.path(),"iid":iid}),cancel).await?;
    let namespace=&value["data"]["namespace"];
    if namespace.is_null() { return Err(ForgeError::NotFound("The work-item namespace is not visible.".into())); }
    if text(namespace,"fullPath")?!=selected.path() { return Err(conflict("Work-item namespace changed.")); }
    if namespace["workItem"].is_null() { return Err(ForgeError::NotFound("The typed work item is absent or not visible.".into())); }
    let item=parse_item(client,context,selected,&namespace["workItem"])?;
    if item.item.iid!=iid { return Err(conflict("Native IID no longer identifies the selected work item.")); }
    Ok(item)
}
async fn types_page(client: &(impl ForgeRequester + ?Sized), selected: &ForgeWorkItemScope, after: &Option<String>, cancel: &CancellationToken) -> Result<(Vec<ForgeWorkItemType>,Option<String>,bool,bool)> {
    cursor(after)?;
    let document=format!("query NoliWorkItemTypes($path:ID!,$after:String) {{ namespace(fullPath:$path) {{ fullPath userPermissions {{ createWorkItem setNewWorkItemMetadata }} workItemTypes(first:20,after:$after) {{ nodes {{ {TYPE_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }} }} }}");
    let value=query(client,&document,json!({"path":selected.path(),"after":after}),cancel).await?;
    let namespace=&value["data"]["namespace"];
    if namespace.is_null() { return Err(ForgeError::NotFound("The selected work-item namespace is not visible.".into())); }
    if text(namespace,"fullPath")?!=selected.path() { return Err(conflict("Work-item namespace changed.")); }
    let connection=&namespace["workItemTypes"];
    let nodes=array(connection,"nodes")?;
    if nodes.len()>PAGE_SIZE { return Err(malformed("Work-item type page exceeds its bound.")); }
    let types=nodes.iter().map(parse_type).collect::<Result<Vec<_>>>()?;
    let mut seen=HashSet::new();
    if types.iter().any(|t|!seen.insert(&t.id)) { return Err(malformed("Duplicate work-item type identity.")); }
    Ok((types,next(connection,after)?,boolean(&namespace["userPermissions"],"createWorkItem")?,boolean(&namespace["userPermissions"],"setNewWorkItemMetadata")?))
}
async fn list_page(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, selected: &ForgeWorkItemScope, after: &Option<String>, search: &Option<String>, type_ids: &[String], cancel: &CancellationToken) -> Result<(Vec<ForgeWorkItem>,Option<String>)> {
    cursor(after)?;
    if search.as_ref().is_some_and(|s|s.len()>1024 || s.chars().any(char::is_control)) || type_ids.len()>100 || type_ids.iter().any(|id|!work_item_gid(id,"WorkItems::Type")) { return Err(input("Use bounded work-item filters with native type IDs.")); }
    let group=matches!(selected,ForgeWorkItemScope::Group {..});
    let scope_args=if group {",includeAncestors:false,includeDescendants:false,excludeProjects:true"} else {""};
    let document=format!("query NoliWorkItems($path:ID!,$after:String,$search:String,$types:[WorkItemsTypeID!]) {{ namespace(fullPath:$path) {{ fullPath workItems(first:20,after:$after,search:$search,workItemTypeIds:$types,sort:CREATED_ASC{scope_args}) {{ nodes {{ {} }} pageInfo {{ hasNextPage endCursor }} }} }} }}",item_fields());
    let value=query(client,&document,json!({"path":selected.path(),"after":after,"search":search,"types":type_ids}),cancel).await?;
    let namespace=&value["data"]["namespace"];
    if namespace.is_null() { return Err(ForgeError::NotFound("The selected work-item namespace is not visible.".into())); }
    if text(namespace,"fullPath")?!=selected.path() { return Err(conflict("Work-item namespace changed.")); }
    let connection=&namespace["workItems"];
    let nodes=array(connection,"nodes")?;
    if nodes.len()>PAGE_SIZE { return Err(malformed("Work-item page exceeds its bound.")); }
    let items=nodes.iter().map(|v|parse_item(client,context,selected,v)).collect::<Result<Vec<_>>>()?;
    let mut seen=HashSet::new();
    if items.iter().any(|v|!seen.insert(&v.item.id)) { return Err(malformed("Duplicate work-item identity in a page.")); }
    Ok((items,next(connection,after)?))
}
async fn children_page(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, parent: &ForgeWorkItem, after: &Option<String>, cancel: &CancellationToken) -> Result<(Vec<ForgeWorkItemRef>,Option<String>)> {
    cursor(after)?;
    if !parent.work_item_type.widgets.iter().any(|w|w=="HIERARCHY") { return Err(unsupported("This native work-item type has no hierarchy widget.")); }
    let document=format!("query NoliWorkItemChildren($path:ID!,$iid:String!,$after:String) {{ namespace(fullPath:$path) {{ workItem(iid:$iid) {{ id widgets {{ type ... on WorkItemWidgetHierarchy {{ children(first:20,after:$after) {{ nodes {{ {REF_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }} }} }} }} }} }}");
    let value=query(client,&document,json!({"path":parent.scope.path(),"iid":parent.item.iid,"after":after}),cancel).await?;
    let item=&value["data"]["namespace"]["workItem"];
    if text(item,"id")?!=parent.item.id { return Err(conflict("Work-item hierarchy target changed.")); }
    let widget=array(item,"widgets")?.iter().find(|w|w["type"].as_str()==Some("HIERARCHY")).ok_or_else(||unsupported("The work-item hierarchy widget is unavailable."))?;
    let connection=&widget["children"];
    let nodes=array(connection,"nodes")?;
    if nodes.len()>PAGE_SIZE { return Err(malformed("Work-item children page exceeds its bound.")); }
    let items=nodes.iter().map(|v|parse_ref(client,context,v)).collect::<Result<Vec<_>>>()?;
    let mut seen=HashSet::new();
    if items.iter().any(|v|!seen.insert(&v.id)) { return Err(malformed("Duplicate child identity.")); }
    Ok((items,next(connection,after)?))
}
pub async fn read(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, request: &ForgeWorkItemsRead, cancel: &CancellationToken) -> Result<ForgeWorkItemsData> {
    let selected=request.scope();
    let creation_target=scope(client,context,selected,cancel).await?;
    match request {
        ForgeWorkItemsRead::Types {after,..} => { let (types,next,can_create,can_set_metadata)=types_page(client,selected,after,cancel).await?; Ok(ForgeWorkItemsData::Types {scope:selected.clone(),creation_target,types,next,can_create,can_set_metadata}) },
        ForgeWorkItemsRead::List {after,search,type_ids,..} => { let (items,next)=list_page(client,context,selected,after,search,type_ids,cancel).await?; Ok(ForgeWorkItemsData::List {items,next}) },
        ForgeWorkItemsRead::Read {iid,..} => Ok(ForgeWorkItemsData::Item {item:current(client,context,selected,iid,cancel).await?}),
        ForgeWorkItemsRead::Children {iid,after,..} => { let parent=current(client,context,selected,iid,cancel).await?; let (items,next)=children_page(client,context,&parent,after,cancel).await?; Ok(ForgeWorkItemsData::Children {parent:parent.handle,items,next}) },
    }
}
fn validate(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeWorkItemMutation) -> Result<()> {
    crate::resources::validate_handle(client.origin(),&op.context,&op.target)?;
    mutation.validate().map_err(input)?;
    if !matches!(&op.payload,ForgeMutationPayload::WorkItem {mutation:approved} if approved==mutation)
        || mutations::payload_digest(&op.payload)?!=op.payload_digest || op.actor.account!=op.context.account
        || op.actor.origin!=op.context.repository.origin || op.actor.authorization_generation!=op.context.authorization_generation
        || op.actor.binding_generation!=op.context.binding_generation || op.actor.user_id.is_empty()
        || matches!(mutation,ForgeWorkItemMutation::Create {..})!=(op.target.kind==ForgeResourceKind::Repository)
        || !matches!(op.target.kind,ForgeResourceKind::Repository|ForgeResourceKind::WorkItem) { return Err(input("Work-item intent differs from its captured typed identity.")); }
    Ok(())
}
fn iid(handle: &ForgeResourceHandle) -> Result<&str> { match &handle.resource { ForgeResourceId::Gitlab {number:Some(number),..} => Ok(number), _ => Err(input("Select a typed GitLab work-item handle with its IID.")) } }
async fn exact_current(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, selected: &ForgeWorkItemScope, cancel: &CancellationToken) -> Result<ForgeWorkItem> {
    let item=current(client,&op.context,selected,iid(&op.target)?,cancel).await?;
    if !item.handle.same_resource(&op.target) { return Err(conflict("The namespace/IID no longer identifies the approved native work item.")); }
    Ok(item)
}
fn widget_inputs(fields: &ForgeWorkItemFields, create: bool) -> Value {
    let mut input=serde_json::Map::new();
    if let Some(title)=&fields.title { input.insert("title".into(),json!(title)); }
    if let Some(confidential)=fields.confidential { input.insert("confidential".into(),json!(confidential)); }
    if let Some(closed)=fields.closed { input.insert("stateEvent".into(),json!(if closed {"CLOSE"} else {"REOPEN"})); }
    for widget in &fields.widgets {
        use ForgeWorkItemWidgetInput::*;
        let (key,value)=match widget {
            Description {description} => ("descriptionWidget",json!({"description":description})),
            Assignees {ids} => ("assigneesWidget",json!({"assigneeIds":ids})),
            Labels {add,remove} => ("labelsWidget",if create {json!({"labelIds":add})} else {json!({"addLabelIds":add,"removeLabelIds":remove})}),
            Milestone {id} => ("milestoneWidget",json!({"milestoneId":id})),
            Iteration {id} => ("iterationWidget",json!({"iterationId":id})),
            Weight {weight} => ("weightWidget",json!({"weight":weight})),
            HealthStatus {health_status} => ("healthStatusWidget",json!({"healthStatus":health_status})),
            Progress {current_value,start_value,end_value} => { let mut value=json!({"currentValue":current_value}); if let Some(v)=start_value {value["startValue"]=json!(v);} if let Some(v)=end_value {value["endValue"]=json!(v);} ("progressWidget",value) },
            StartAndDueDate {start_date,due_date,is_fixed} => ("startAndDueDateWidget",json!({"startDate":start_date,"dueDate":due_date,"isFixed":is_fixed})),
            Color {color} => ("colorWidget",json!({"color":color})),
            Status {id} => ("statusWidget",json!({"status":id})),
            Hierarchy {parent,children} => ("hierarchyWidget",if create {json!({"parentId":parent})} else {json!({"parentId":parent,"childrenIds":children})}),
        };
        input.insert(key.into(),value);
    }
    Value::Object(input)
}
fn metadata_change(fields: &ForgeWorkItemFields) -> bool { fields.confidential.is_some() || fields.widgets.iter().any(|w| !matches!(w,ForgeWorkItemWidgetInput::Description {..}|ForgeWorkItemWidgetInput::Hierarchy {..})) }
async fn check_widgets(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, _selected: &ForgeWorkItemScope, work_type: &ForgeWorkItemType, fields: &ForgeWorkItemFields, item: Option<&ForgeWorkItem>, cancel: &CancellationToken) -> Result<()> {
    for widget in &fields.widgets {
        if !work_type.widgets.iter().any(|v|v==widget.native_type()) { return Err(unsupported("This work-item type does not support one of the requested native widgets.")); }
        if let ForgeWorkItemWidgetInput::Status {id}=widget {
            if !work_type.allowed_statuses.iter().any(|status|status.id==*id) { return Err(unsupported("This status is not allowed by the native work-item type lifecycle.")); }
        }
        if let ForgeWorkItemWidgetInput::Hierarchy {parent,children}=widget {
            if item.is_some_and(|item|!item.permissions.admin_parent_link) { return Err(denied()); }
            if !work_type.hierarchy_types_complete { return Err(unsupported("Hierarchy type definitions were truncated; no hierarchy mutation was prepared.")); }
            for (id,is_parent) in parent.iter().map(|id|(id,true)).chain(children.iter().map(|id|(id,false))) {
                if item.is_some_and(|item|item.item.id==*id) { return Err(input("A work item cannot be its own parent or child.")); }
                // Resolve the global identity without guessing an IID or using generic issue data.
                let document=format!("query NoliWorkItemRelation($id:ID!) {{ node(id:$id) {{ ... on WorkItem {{ {} }} }} }}",item_fields());
                let value=query(client,&document,json!({"id":id}),cancel).await?;
                let value=&value["data"]["node"];
                if value.is_null() { return Err(ForgeError::NotFound("The selected hierarchy relation is not visible.".into())); }
                let relation_scope=if value["project"].is_null() {
                    let id=gid(text(&value["namespace"],"id")?,"Group")?.strip_prefix("gid://gitlab/Group/").ok_or_else(||malformed("Invalid group namespace ID."))?;
                    ForgeWorkItemScope::Group {group_id:id.into(),full_path:text(&value["namespace"],"fullPath")?.into()}
                } else {
                    let id=gid(text(&value["project"],"id")?,"Project")?.strip_prefix("gid://gitlab/Project/").ok_or_else(||malformed("Invalid project namespace ID."))?;
                    ForgeWorkItemScope::Project {project_id:id.into(),full_path:text(&value["project"],"fullPath")?.into()}
                };
                let relation=parse_item(client,&op.context,&relation_scope,value)?;
                if relation.item.id!=*id { return Err(conflict("Hierarchy relation identity changed.")); }
                let allowed=if is_parent {&work_type.allowed_parent_types} else {&work_type.allowed_child_types};
                if !allowed.contains(&relation.item.type_id) { return Err(unsupported("The native hierarchy definition does not permit this related work-item type.")); }
                if !relation.permissions.admin_parent_link { return Err(denied()); }
                let reciprocal=if is_parent {&relation.work_item_type.allowed_child_types} else {&relation.work_item_type.allowed_parent_types};
                if !relation.work_item_type.hierarchy_types_complete || !reciprocal.contains(&work_type.id) { return Err(unsupported("The related work item's hierarchy definition does not permit this link.")); }
            }
        }
    }
    Ok(())
}
/// Produces one typed request. The common executor revalidates it after admission.
pub async fn prepare(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeWorkItemMutation, cancel: &CancellationToken) -> Result<ApiRequest> {
    validate(client,op,mutation)?;
    let selected=mutation.scope();
    scope(client,&op.context,selected,cancel).await?;
    let (name,input_type,mut input)=match mutation {
        ForgeWorkItemMutation::Create {type_id,title,fields,..} => {
            if op.precondition!=ForgeMutationPrecondition::Create { return Err(conflict("Creation requires its exact create precondition.")); }
            let mut after=None;
            let mut seen=HashSet::new();
            let mut found=None;
            for _ in 0..MAX_SCAN_PAGES {
                let (types,next,can_create,can_metadata)=types_page(client,selected,&after,cancel).await?;
                if !can_create || metadata_change(fields) && !can_metadata { return Err(denied()); }
                for native_type in types {
                    if !seen.insert(native_type.id.clone()) { return Err(malformed("Work-item type pages repeated an identity.")); }
                    if native_type.id==*type_id { found=Some(native_type); }
                }
                after=next;
                if after.is_none() {break;}
            }
            if after.is_some() { return Err(unsupported("Work-item type discovery exceeded its pagination bound.")); }
            let work_type=found.ok_or_else(||unsupported("The explicit work-item type is not available in this namespace."))?;
            if !work_type.can_create {return Err(denied());}
            if !work_type.widgets.iter().any(|w|w=="DESCRIPTION") { return Err(unsupported("Creation needs a native description widget for durable operation correlation.")); }
            if fields.widgets.iter().any(|w|matches!(w,ForgeWorkItemWidgetInput::Labels {remove,..} if !remove.is_empty())) { return Err(input("New work items cannot remove labels.")); }
            check_widgets(client,op,selected,&work_type,fields,None,cancel).await?;
            let mut input=widget_inputs(fields,true);
            let body=fields.widgets.iter().find_map(|w|if let ForgeWorkItemWidgetInput::Description {description}=w {Some(description.as_str())} else {None}).unwrap_or("");
            input["namespacePath"]=json!(selected.path()); input["workItemTypeId"]=json!(type_id); input["title"]=json!(title);
            input["descriptionWidget"]=json!({"description":format!("{body}\n\n{}",mutations::marker(op))});
            ("workItemCreate","WorkItemCreateInput",input)
        },
        ForgeWorkItemMutation::Update {fields,..} => {
            let item=exact_current(client,op,selected,cancel).await?;
            if !matches!(&op.precondition,ForgeMutationPrecondition::UpdatedAt {value} if *value==item.updated_at) { return Err(conflict("Work item changed. Read its typed state and approve a fresh edit.")); }
            if !item.permissions.update || metadata_change(fields) && !item.permissions.set_metadata { return Err(denied()); }
            check_widgets(client,op,selected,&item.work_item_type,fields,Some(&item),cancel).await?;
            let mut input=widget_inputs(fields,false); input["id"]=json!(item.item.id);
            ("workItemUpdate","WorkItemUpdateInput",input)
        },
        ForgeWorkItemMutation::Delete {..} => {
            let item=exact_current(client,op,selected,cancel).await?;
            if !matches!(&op.precondition,ForgeMutationPrecondition::UpdatedAt {value} if *value==item.updated_at) { return Err(conflict("Work item changed before deletion. Review and confirm the current item.")); }
            if !item.permissions.delete { return Err(denied()); }
            ("workItemDelete","WorkItemDeleteInput",json!({"id":item.item.id}))
        },
    };
    input["clientMutationId"]=json!(op.operation_id);
    let result=if name=="workItemDelete" {"namespace { fullPath }"} else {"workItem { id iid namespace { fullPath } }"};
    ApiRequest::graphql_mutation(&format!("mutation NoliWorkItemChange($input:{input_type}!) {{ {name}(input:$input) {{ clientMutationId errors {result} }} }}"),json!({"input":input}),100)
}
/// A successful delete receipt is stronger evidence than an ambiguous later 404.
pub fn acknowledge(op: &ForgeMutationIdentity, response: &ApiResponse) -> Result<Option<ForgeMutationEvidence>> {
    let ForgeMutationPayload::WorkItem {mutation}=&op.payload else {return Err(input("Not a typed work-item operation."));};
    let value:Value=response.json()?;
    if value.get("errors").is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|v|!v.is_empty())) { return Err(ForgeError::UnknownOutcome("The work-item mutation returned partial errors; reconcile without replay.".into())); }
    let name=match mutation {ForgeWorkItemMutation::Create {..}=>"workItemCreate",ForgeWorkItemMutation::Update {..}=>"workItemUpdate",ForgeWorkItemMutation::Delete {..}=>"workItemDelete"};
    let receipt=&value["data"][name];
    if text(receipt,"clientMutationId")?!=op.operation_id || !array(receipt,"errors")?.is_empty() { return Err(ForgeError::UnknownOutcome("The native work-item mutation did not return an exact successful receipt.".into())); }
    if let ForgeWorkItemMutation::Delete {scope,..}=mutation {
        if text(&receipt["namespace"],"fullPath")?!=scope.path() { return Err(conflict("Deletion receipt belongs to another namespace.")); }
        let ForgeResourceId::Gitlab {id,..}=&op.target.resource else {return Err(input("Not a GitLab native work item."));};
        return Ok(Some(ForgeMutationEvidence::WorkItem {evidence:ForgeWorkItemEvidence::Deleted {id:format!("gid://gitlab/WorkItem/{id}"),scope:scope.clone(),operation_id:op.operation_id.clone()}}));
    }
    Ok(None)
}
async fn hierarchy_matches(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, item: &ForgeWorkItem, fields: &ForgeWorkItemFields, cancel: &CancellationToken) -> Result<bool> {
    let requested=fields.widgets.iter().find_map(|w|if let ForgeWorkItemWidgetInput::Hierarchy {children,..}=w {Some(children)} else {None});
    let Some(requested)=requested.filter(|v|!v.is_empty()) else {return Ok(true);};
    let mut after=None; let mut children=HashSet::new(); let mut cursors=HashSet::new();
    for _ in 0..MAX_SCAN_PAGES {
        let (items,next)=children_page(client,&op.context,item,&after,cancel).await?;
        for child in items { if !children.insert(child.id) {return Err(malformed("Hierarchy pages repeated a child."));} }
        after=next;
        if after.is_none() {return Ok(requested.iter().all(|id|children.contains(id)));}
        if !cursors.insert(after.clone()) {return Err(malformed("Hierarchy pages repeated a cursor."));}
    }
    Ok(false)
}
/// Read-only reconciliation never recreates an item or retries a lost deletion.
pub async fn reconcile(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeWorkItemMutation, cancel: &CancellationToken) -> Result<Reconciliation> {
    validate(client,op,mutation)?;
    scope(client,&op.context,mutation.scope(),cancel).await?;
    let unknown=||Reconciliation::Unknown("The exact typed work-item outcome is not proven. No mutation was retried.".into());
    let item=match mutation {
        ForgeWorkItemMutation::Delete {..} => return Ok(unknown()),
        ForgeWorkItemMutation::Update {scope,fields} => {
            let item=match exact_current(client,op,scope,cancel).await {Ok(v)=>v,Err(ForgeError::NotFound(_))=>return Ok(unknown()),Err(error)=>return Err(error)};
            if !work_item_fields_match(&item,fields,false,op) || !hierarchy_matches(client,op,&item,fields,cancel).await? {return Ok(unknown());}
            item
        },
        ForgeWorkItemMutation::Create {scope,type_id,title,fields} => {
            let mut after=None; let mut found=None; let mut seen=HashSet::new(); let mut cursors=HashSet::new();
            for _ in 0..MAX_SCAN_PAGES {
                let (items,next)=list_page(client,&op.context,scope,&after,&Some(op.operation_id.clone()),std::slice::from_ref(type_id),cancel).await?;
                for item in items {
                    if !seen.insert(item.item.id.clone()) {return Err(malformed("Work-item reconciliation pages repeated an identity."));}
                    let marker=mutations::marker(op);
                    let marked=item.widgets.iter().any(|w|matches!(w,ForgeWorkItemWidget::Description {description} if description.contains(&marker)));
                    if !marked {continue;}
                    if item.author_id.as_deref()!=Some(format!("gid://gitlab/User/{}",op.actor.user_id).as_str()) {return Ok(Reconciliation::Conflict("The marked work item belongs to a different author.".into()));}
                    if found.is_some() {return Ok(Reconciliation::Conflict("Several native work items carry the same operation marker.".into()));}
                    if !work_item_title_matches(&item.item.title,title) || item.item.type_id!=*type_id || !work_item_fields_match(&item,fields,true,op) {return Ok(Reconciliation::Conflict("The marked work item differs from the approved typed creation.".into()));}
                    found=Some(item);
                }
                after=next;
                if after.is_none() {break;}
                if !cursors.insert(after.clone()) {return Err(malformed("Work-item reconciliation repeated a cursor."));}
            }
            if after.is_some() {return Ok(unknown());}
            let Some(item)=found else {return Ok(unknown());};
            item
        },
    };
    let linked_children=match mutation {ForgeWorkItemMutation::Update {fields,..}=>fields.widgets.iter().find_map(|w|if let ForgeWorkItemWidgetInput::Hierarchy {children,..}=w {Some(children.clone())} else {None}).unwrap_or_default(),_=>Vec::new()};
    Ok(Reconciliation::Acknowledged(ForgeMutationEvidence::WorkItem {evidence:ForgeWorkItemEvidence::Present {item,linked_children}}))
}

#[cfg(test)]
#[path = "work_items_tests.rs"]
mod tests;
