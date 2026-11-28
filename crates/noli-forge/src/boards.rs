//! Account-scoped native board observations and single-operation write preparation.
//! Provider text is untrusted display data. No request uses a provider-supplied URL.
use noli_ui_api::*;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, origins::{resolve_repository, RepositorySelector}, resources::{resource_handle, validate_handle}, transport::{ApiRequest, ForgeRequester, request_rest_page}};

type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn conflict(message: &str) -> ForgeError { ForgeError::Conflict(message.into()) }
fn malformed() -> ForgeError { ForgeError::Failed("The native board response is incomplete or invalid.".into()) }
fn inaccessible() -> ForgeError { ForgeError::PermissionDenied("This account cannot access the selected project or board. Check its project permissions and token scopes.".into()) }
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> { value[key].as_str().ok_or_else(malformed) }
fn numeric(value: &Value) -> Result<String> { value.as_u64().filter(|v| *v > 0).map(|v| v.to_string()).ok_or_else(malformed) }
fn integer(value: &str) -> Result<u64> { value.parse::<u64>().ok().filter(|v| *v > 0 && v.to_string() == value).ok_or_else(|| input("Invalid native board identity.")) }
fn node(value: &str) -> Result<()> { if !value.is_empty() && value.len() <= 256 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-=".contains(&b)) { Ok(()) } else { Err(input("Invalid native project identity.")) } }
fn array(value: &Value) -> Result<&Vec<Value>> { value.as_array().ok_or_else(malformed) }
fn cursor(value: &Option<String>) -> Result<()> { if value.as_ref().is_none_or(|v| !v.is_empty() && v.len() <= 1024 && !v.chars().any(char::is_control)) { Ok(()) } else { Err(input("Invalid board cursor.")) } }
fn ordinal(value: &Option<String>) -> Result<u32> { let page = value.as_ref().map_or(Ok(1),|v| v.parse::<u32>().map_err(|_| input("Invalid board page.")))?; if (1..=20).contains(&page) { Ok(page) } else { Err(input("Board page exceeds its bound.")) } }
fn rest_error(error: ForgeError) -> ForgeError { match error { ForgeError::NotFound(_) | ForgeError::PermissionDenied(_) => inaccessible(), other => other } }
async fn get(client: &(impl ForgeRequester + ?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    let response = client.request(ApiRequest::get(path),cancel).await.map_err(rest_error)?;
    if response.status != 200 { return Err(malformed()); }
    response.json()
}
async fn graphql(client: &(impl ForgeRequester + ?Sized), document: &str, variables: Value, cancel: &CancellationToken) -> Result<Value> {
    let value: Value = client.request(ApiRequest::graphql_query(document,variables,10)?,cancel).await.map_err(rest_error)?.json()?;
    // Partial data must never turn an inaccessible project into an empty board.
    if value.get("errors").is_some_and(|v| v.as_array().is_none_or(|v| !v.is_empty())) { return Err(inaccessible()); }
    if !value["data"].is_object() { return Err(malformed()); }
    Ok(value["data"].clone())
}
async fn repository(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<ForgeRepository> {
    if context.repository.origin != client.origin().id || context.origin_revision != client.origin().revision || context.ca_policy != client.origin().ca_policy { return Err(conflict("Board deployment changed.")); }
    let resolved = resolve_repository(client,RepositorySelector::Stable(context.repository.id.clone()),cancel).await?;
    if resolved.repository.repository != context.repository { return Err(conflict("Board repository changed.")); }
    Ok(resolved.repository)
}
fn page_info(connection: &Value) -> Result<Option<String>> {
    match connection["pageInfo"]["hasNextPage"].as_bool() {
        Some(false) => Ok(None),
        Some(true) => { let next = text(&connection["pageInfo"],"endCursor")?.to_owned(); cursor(&Some(next.clone()))?; Ok(Some(next)) },
        None => Err(malformed()),
    }
}
fn complete(connection: &Value) -> Result<()> {
    if page_info(connection)?.is_some() { return Err(ForgeError::Unsupported("This board exceeds the native field or repository bound. Open it upstream.".into())); }
    Ok(())
}

const PROJECT: &str = "query NoliBoard($id:ID!){node(id:$id){... on ProjectV2{id title viewerCanUpdate repositories(first:100){nodes{databaseId} pageInfo{hasNextPage endCursor}} fields(first:100){nodes{__typename ... on ProjectV2Field{id name dataType} ... on ProjectV2SingleSelectField{id name options{id name}} ... on ProjectV2IterationField{id name configuration{iterations{id title} completedIterations{id title}}}} pageInfo{hasNextPage endCursor}}}}}";
const ITEM_FIELDS: &str = "fragment NoliFields on ProjectV2Item {id updatedAt project{id} fieldValues(first:100){nodes{__typename ... on ProjectV2ItemFieldTextValue{text field{... on ProjectV2Field{id}}} ... on ProjectV2ItemFieldNumberValue{number field{... on ProjectV2Field{id}}} ... on ProjectV2ItemFieldDateValue{date field{... on ProjectV2Field{id}}} ... on ProjectV2ItemFieldSingleSelectValue{optionId field{... on ProjectV2SingleSelectField{id}}} ... on ProjectV2ItemFieldIterationValue{iterationId field{... on ProjectV2IterationField{id}}}} pageInfo{hasNextPage endCursor}} content{__typename ... on Issue{id databaseId number title url repository{databaseId}} ... on PullRequest{id databaseId number title url repository{databaseId}}}}";

fn project_fields(value: &Value) -> Result<Vec<ForgeProjectField>> {
    complete(value)?;
    let mut fields = Vec::new();
    for field in array(&value["nodes"])? {
        let kind = match text(field,"__typename")? {
            "ProjectV2SingleSelectField" => ForgeProjectFieldKind::SingleSelect { options: array(&field["options"])?.iter().map(|v| Ok(ForgeBoardOption { id:text(v,"id")?.into(),name:text(v,"name")?.into() })).collect::<Result<_>>()? },
            "ProjectV2IterationField" => {
                let mut iterations = Vec::new();
                for key in ["iterations","completedIterations"] { for v in array(&field["configuration"][key])? { iterations.push(ForgeBoardOption { id:text(v,"id")?.into(),name:text(v,"title")?.into() }); } }
                ForgeProjectFieldKind::Iteration { iterations }
            },
            "ProjectV2Field" => match text(field,"dataType")? { "TEXT" => ForgeProjectFieldKind::Text, "NUMBER" => ForgeProjectFieldKind::Number, "DATE" => ForgeProjectFieldKind::Date, _ => continue },
            _ => continue,
        };
        fields.push(ForgeProjectField {id:text(field,"id")?.into(),name:text(field,"name")?.into(),kind});
    }
    Ok(fields)
}
fn project_values(value: &Value) -> Result<Vec<ForgeProjectFieldValue>> {
    complete(value)?;
    let mut fields = Vec::new();
    for field in array(&value["nodes"])? {
        let value = match text(field,"__typename")? {
            "ProjectV2ItemFieldTextValue" => ForgeProjectValue::Text(text(field,"text")?.into()),
            "ProjectV2ItemFieldNumberValue" => ForgeProjectValue::Number(field["number"].as_number().ok_or_else(malformed)?.to_string()),
            "ProjectV2ItemFieldDateValue" => ForgeProjectValue::Date(text(field,"date")?.into()),
            "ProjectV2ItemFieldSingleSelectValue" => ForgeProjectValue::SingleSelect(text(field,"optionId")?.into()),
            "ProjectV2ItemFieldIterationValue" => ForgeProjectValue::Iteration(text(field,"iterationId")?.into()),
            _ => continue,
        };
        let field_id = text(&field["field"],"id")?.to_owned();
        if fields.iter().any(|v: &ForgeProjectFieldValue| v.field_id == field_id) { return Err(malformed()); }
        fields.push(ForgeProjectFieldValue {field_id,value});
    }
    Ok(fields)
}
fn gitlab_scope(value: &Value) -> Result<ForgeGitlabBoardScope> {
    let optional = |key| if value[key].is_null() { Ok(None) } else { numeric(&value[key]["id"]).map(Some) };
    Ok(ForgeGitlabBoardScope {
        labels: match value.get("labels") { None | Some(Value::Null) => Vec::new(), Some(v) => array(v)?.iter().map(|v| text(v,"name").map(str::to_owned)).collect::<Result<_>>()? },
        milestone_id:optional("milestone")?, assignee_id:optional("assignee")?, iteration_id:optional("iteration")?,
        weight:match value.get("weight") { None | Some(Value::Null) => None, Some(v) => Some(v.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(malformed)?) },
    })
}
fn gitlab_list(value: &Value) -> Result<ForgeBoardList> {
    let kinds = ["label","milestone","assignee","iteration"].into_iter().filter(|key| value[*key].is_object()).collect::<Vec<_>>();
    if kinds.len() != 1 { return Err(ForgeError::Unsupported("This native board list type is not supported.".into())); }
    let key = kinds[0]; let content = &value[key];
    let (name,scope) = match key {
        "label" => { let name = text(content,"name")?.to_owned(); (name.clone(),ForgeBoardListScope::Label {name}) },
        "milestone" => (text(content,"title")?.into(),ForgeBoardListScope::Milestone {id:numeric(&content["id"])?}),
        "assignee" => (text(content,"username")?.into(),ForgeBoardListScope::Assignee {id:numeric(&content["id"])?}),
        "iteration" => (content["title"].as_str().or_else(|| content["start_date"].as_str()).ok_or_else(malformed)?.into(),ForgeBoardListScope::Iteration {id:numeric(&content["id"])?}),
        _ => return Err(malformed()),
    };
    Ok(ForgeBoardList {id:numeric(&value["id"])?,name,scope})
}
pub async fn definition(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, board: &ForgeBoardId, cancel: &CancellationToken) -> Result<ForgeBoardDefinition> {
    match (&context.repository.id,board) {
        (StableRepositoryId::Github { repository_id,.. },ForgeBoardId::Github {project_id}) => {
            node(project_id)?;
            let data = graphql(client,PROJECT,json!({"id":project_id}),cancel).await?;
            let value = &data["node"];
            if value.is_null() { return Err(inaccessible()); }
            if text(value,"id")? != project_id { return Err(malformed()); }
            // Project metadata is available only through a native repository link.
            complete(&value["repositories"])?;
            if !array(&value["repositories"]["nodes"])?.iter().any(|v| v["databaseId"].as_u64().is_some_and(|id| id.to_string() == *repository_id)) { return Err(ForgeError::PermissionDenied("This project is not linked to the selected repository.".into())); }
            Ok(ForgeBoardDefinition::Github {project_id:project_id.clone(),name:text(value,"title")?.into(),can_update:value["viewerCanUpdate"].as_bool().ok_or_else(malformed)?,fields:project_fields(&value["fields"])?})
        },
        (StableRepositoryId::Gitlab {project_id},ForgeBoardId::Gitlab {board_id}) => {
            integer(project_id)?; integer(board_id)?;
            let value = get(client,format!("projects/{project_id}/boards/{board_id}"),cancel).await?;
            if numeric(&value["id"])? != *board_id || numeric(&value["project"]["id"])? != *project_id { return Err(malformed()); }
            let project = get(client,format!("projects/{project_id}"),cancel).await?;
            let can_update = ["project_access","group_access"].into_iter().any(|key| project["permissions"][key]["access_level"].as_u64().is_some_and(|level| level >= 30)) && project["archived"].as_bool() == Some(false);
            let mut lists = Vec::new();
            for page in 1..=20 {
                let result = request_rest_page::<Value>(client,ApiRequest::get(format!("projects/{project_id}/boards/{board_id}/lists")),"",page,50,cancel).await.map_err(rest_error)?;
                for item in result.items { lists.push(gitlab_list(&item)?); }
                if result.truncated { return Err(ForgeError::Unsupported("This board exceeds the native list bound.".into())); }
                if result.next_page.is_none() { break; }
                if page == 20 { return Err(ForgeError::Unsupported("This board exceeds the native list bound.".into())); }
            }
            Ok(ForgeBoardDefinition::Gitlab {board_id:board_id.clone(),name:text(&value,"name")?.into(),can_update,scope:gitlab_scope(&value)?,lists})
        },
        _ => Err(input("The board belongs to another provider.")),
    }
}
fn github_item(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, project: &str, value: &Value) -> Result<Option<ForgeBoardItem>> {
    let content = &value["content"];
    // Drafts, redacted content and other repositories are not this repository's tasks.
    if content.is_null() || !matches!(content["__typename"].as_str(),Some("Issue" | "PullRequest")) { return Ok(None); }
    if numeric(&content["repository"]["databaseId"])? != context.repository.id.provider_id() { return Ok(None); }
    if text(&value["project"],"id")? != project { return Err(malformed()); }
    let web = text(content,"url")?.to_owned();
    let issue = resource_handle(client.origin(),&context.account,&context.repository.id,if content["__typename"] == "Issue" {ForgeResourceKind::Issue} else {ForgeResourceKind::Review},ForgeResourceId::Github {id:numeric(&content["databaseId"])?,node_id:Some(text(content,"id")?.into()),number:Some(numeric(&content["number"])?)},web.clone())?;
    let handle = resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::ProjectItem,ForgeResourceId::GithubNode {node_id:text(value,"id")?.into()},web)?;
    Ok(Some(ForgeBoardItem {handle,issue,title:text(content,"title")?.into(),updated_at:text(value,"updatedAt")?.into(),fields:project_values(&value["fieldValues"])?}))
}
fn list_query(scope: &ForgeGitlabBoardScope, list: &ForgeBoardListScope) -> Result<Option<Vec<(String,String)>>> {
    let mut labels = scope.labels.clone(); let mut milestone = scope.milestone_id.clone(); let mut assignee = scope.assignee_id.clone(); let mut iteration = scope.iteration_id.clone();
    let slot = match list {
        ForgeBoardListScope::Label {name} => { if name.contains(',') { return Err(input("This label cannot be represented by the native board filter.")); } if !labels.contains(name) { labels.push(name.clone()); } None },
        ForgeBoardListScope::Milestone {id} => Some((&mut milestone,id)),
        ForgeBoardListScope::Assignee {id} => { assignee = Some(id.clone()); None },
        ForgeBoardListScope::Iteration {id} => Some((&mut iteration,id)),
    };
    if let Some((slot,id)) = slot { if slot.as_ref().is_some_and(|value| value != id) { return Ok(None); } *slot = Some(id.clone()); }
    if labels.iter().any(|v| v.contains(',')) { return Err(input("This board label cannot be represented by the native filter.")); }
    let mut query = vec![("scope".into(),"all".into()),("state".into(),"opened".into())];
    if !labels.is_empty() { query.push(("labels".into(),labels.join(","))); }
    // REST milestone_id accepts timebox keywords, not a native numeric ID. Filter
    // native milestone identities below, retaining provider pagination.
    for (key,value) in [("assignee_id",assignee),("iteration_id",iteration),("weight",scope.weight.map(|v| v.to_string()))] { if let Some(value) = value { query.push((key.into(),value)); } }
    Ok(Some(query))
}

fn in_list(value: &Value, scope: &ForgeBoardListScope) -> Result<bool> {
    Ok(match scope {
        ForgeBoardListScope::Label {name} => array(&value["labels"])?.iter().any(|v| v.as_str() == Some(name)),
        ForgeBoardListScope::Assignee {id} => array(&value["assignees"])?.iter().any(|v| v["id"].as_u64().is_some_and(|v| v.to_string() == *id)),
        ForgeBoardListScope::Milestone {id} => !value["milestone"].is_null() && numeric(&value["milestone"]["id"])? == *id,
        ForgeBoardListScope::Iteration {id} => !value["iteration"].is_null() && numeric(&value["iteration"]["id"])? == *id,
    })
}
fn in_board(value: &Value, scope: &ForgeGitlabBoardScope) -> Result<bool> {
    for name in &scope.labels { if !in_list(value,&ForgeBoardListScope::Label {name:name.clone()})? { return Ok(false); } }
    for condition in [scope.milestone_id.as_ref().map(|id| ForgeBoardListScope::Milestone {id:id.clone()}),scope.assignee_id.as_ref().map(|id| ForgeBoardListScope::Assignee {id:id.clone()}),scope.iteration_id.as_ref().map(|id| ForgeBoardListScope::Iteration {id:id.clone()})].into_iter().flatten() {
        if !in_list(value,&condition)? { return Ok(false); }
    }
    Ok(scope.weight.is_none_or(|weight| value["weight"].as_u64() == Some(u64::from(weight))))
}

pub async fn read(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, read: &ForgeBoardRead, cancel: &CancellationToken) -> Result<ForgeBoardData> {
    let native = repository(client,context,cancel).await?;
    match read {
        ForgeBoardRead::Discover {after} => {
            cursor(after)?;
            let page = match &context.repository.id {
                StableRepositoryId::Github {node_id,..} => {
                    let data = graphql(client,"query NoliBoards($id:ID!,$after:String){node(id:$id){... on Repository{id projectsV2(first:50,after:$after){nodes{id title} pageInfo{hasNextPage endCursor}}}}}",json!({"id":node_id,"after":after}),cancel).await?;
                    if data["node"].is_null() { return Err(inaccessible()); }
                    let connection = &data["node"]["projectsV2"];
                    ForgeBoardPage {items:array(&connection["nodes"])?.iter().map(|v| Ok(ForgeBoardSummary {id:ForgeBoardId::Github {project_id:text(v,"id")?.into()},name:text(v,"title")?.into()})).collect::<Result<_>>()?,next:page_info(connection)?,truncated:false}
                },
                StableRepositoryId::Gitlab {project_id} => {
                    let page = request_rest_page::<Value>(client,ApiRequest::get(format!("projects/{project_id}/boards")),"",ordinal(after)?,50,cancel).await.map_err(rest_error)?;
                    ForgeBoardPage {items:page.items.iter().map(|v| { if numeric(&v["project"]["id"])? != *project_id { return Err(malformed()); } Ok(ForgeBoardSummary {id:ForgeBoardId::Gitlab {board_id:numeric(&v["id"])?},name:text(v,"name")?.into()}) }).collect::<Result<_>>()?,next:page.next_page.map(|v| v.to_string()),truncated:page.truncated}
                },
            };
            Ok(ForgeBoardData::Boards(page))
        },
        ForgeBoardRead::Definition {board} => definition(client,context,board,cancel).await.map(ForgeBoardData::Definition),
        ForgeBoardRead::Items {board,list_id,after} => {
            cursor(after)?;
            let definition = definition(client,context,board,cancel).await?;
            let page = match definition {
                ForgeBoardDefinition::Github {project_id,..} => {
                    if list_id.is_some() { return Err(input("GitHub grouping is by native project field, not a synthetic list.")); }
                    let document = format!("query NoliBoardItems($id:ID!,$after:String){{node(id:$id){{... on ProjectV2{{items(first:50,after:$after){{nodes{{...NoliFields}} pageInfo{{hasNextPage endCursor}}}}}}}}}} {ITEM_FIELDS}");
                    let data = graphql(client,&document,json!({"id":project_id,"after":after}),cancel).await?;
                    if data["node"].is_null() { return Err(inaccessible()); }
                    let connection = &data["node"]["items"];
                    let mut items = Vec::new();
                    for value in array(&connection["nodes"])? { if let Some(value) = github_item(client,context,&project_id,value)? { items.push(value); } }
                    ForgeBoardPage {items,next:page_info(connection)?,truncated:false}
                },
                ForgeBoardDefinition::Gitlab {scope,lists,..} => {
                    let list = lists.iter().find(|v| Some(&v.id) == list_id.as_ref()).ok_or_else(|| input("Select a native board list."))?;
                    let Some(query) = list_query(&scope,&list.scope)? else { return Ok(ForgeBoardData::Items(ForgeBoardPage {items:vec![],next:None,truncated:false})); };
                    let project = context.repository.id.provider_id();
                    let mut request = ApiRequest::get(format!("projects/{project}/issues")); request.query = query;
                    let result = request_rest_page::<Value>(client,request,"",ordinal(after)?,50,cancel).await.map_err(rest_error)?;
                    let mut items = Vec::new();
                    for v in &result.items {
                        if numeric(&v["project_id"])? != project { return Err(malformed()); }
                        if !in_board(v,&scope)? || !in_list(v,&list.scope)? { continue; }
                        let number = numeric(&v["iid"])?;
                        let issue = resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::Issue,ForgeResourceId::Gitlab {id:numeric(&v["id"])?,number:Some(number.clone())},format!("{}/-/issues/{number}",native.web_url.trim_end_matches('/')))?;
                        items.push(ForgeBoardItem {handle:issue.clone(),issue,title:text(v,"title")?.into(),updated_at:text(v,"updated_at")?.into(),fields:vec![]});
                    }
                    ForgeBoardPage {items,next:result.next_page.map(|v| v.to_string()),truncated:result.truncated}
                },
            };
            Ok(ForgeBoardData::Items(page))
        },
    }
}

pub fn validate_data(context: &ForgeCacheContext, read: &ForgeBoardRead, data: &ForgeBoardData) -> Result<()> {
    let same_provider = |board: &ForgeBoardId| matches!((board,&context.repository.id),(ForgeBoardId::Github {..},StableRepositoryId::Github {..}) | (ForgeBoardId::Gitlab {..},StableRepositoryId::Gitlab {..}));
    match (read,data) {
        (ForgeBoardRead::Discover {..},ForgeBoardData::Boards(page)) if page.items.len() <= 50 && page.items.iter().all(|v| same_provider(&v.id)) => Ok(()),
        (ForgeBoardRead::Definition {board:ForgeBoardId::Github {project_id}},ForgeBoardData::Definition(ForgeBoardDefinition::Github {project_id:actual,..})) if project_id == actual && context.repository.id.provider() == ForgeKind::Github => Ok(()),
        (ForgeBoardRead::Definition {board:ForgeBoardId::Gitlab {board_id}},ForgeBoardData::Definition(ForgeBoardDefinition::Gitlab {board_id:actual,..})) if board_id == actual && context.repository.id.provider() == ForgeKind::Gitlab => Ok(()),
        (ForgeBoardRead::Items {board,..},ForgeBoardData::Items(page)) if same_provider(board) && page.items.len() <= 50 => {
            for item in &page.items { item.handle.validate_for(context).map_err(input)?; item.issue.validate_for(context).map_err(input)?; }
            Ok(())
        },
        _ => Err(input("Board observation does not match the selected account, repository or request.")),
    }
}

async fn project_item(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, project_id: &str, cancel: &CancellationToken) -> Result<ForgeBoardItem> {
    let ForgeResourceId::GithubNode {node_id} = &op.target.resource else { return Err(input("A native project item is required.")); };
    if op.target.kind != ForgeResourceKind::ProjectItem { return Err(input("A native project item is required.")); }
    node(node_id)?;
    let document = format!("query NoliBoardItem($id:ID!){{node(id:$id){{... on ProjectV2Item{{...NoliFields}}}}}} {ITEM_FIELDS}");
    let value = graphql(client,&document,json!({"id":node_id}),cancel).await?;
    let item = github_item(client,&op.context,project_id,&value["node"])?.ok_or_else(inaccessible)?;
    if !item.handle.same_resource(&op.target) { return Err(conflict("The native project item changed.")); }
    Ok(item)
}
async fn gitlab_issue(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, cancel: &CancellationToken) -> Result<Value> {
    let (ForgeResourceId::Gitlab {id,number:Some(number)},StableRepositoryId::Gitlab {project_id}) = (&op.target.resource,&op.context.repository.id) else { return Err(input("Select a GitLab issue.")); };
    if op.target.kind != ForgeResourceKind::Issue { return Err(input("Select a GitLab issue.")); }
    integer(number)?;
    let value = get(client,format!("projects/{project_id}/issues/{number}"),cancel).await?;
    if numeric(&value["id"])? != *id || numeric(&value["project_id"])? != *project_id { return Err(conflict("The native issue changed.")); }
    Ok(value)
}
fn checked_mutation(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeBoardMutation) -> Result<()> {
    validate_handle(client.origin(),&op.context,&op.target)?;
    mutation.validate().map_err(input)?;
    if op.actor.account != op.context.account || op.actor.origin != op.context.repository.origin || op.actor.authorization_generation != op.context.authorization_generation || op.actor.binding_generation != op.context.binding_generation || op.actor.user_id.is_empty() || crate::mutations::payload_digest(&op.payload)? != op.payload_digest { return Err(input("Board operation authority changed.")); }
    if !matches!(&op.payload,ForgeMutationPayload::Board {mutation:bound} if bound == mutation) { return Err(input("Board intent differs from the approved payload.")); }
    Ok(())
}
fn updated(op: &ForgeMutationIdentity, value: &str) -> Result<()> {
    if matches!(&op.precondition,ForgeMutationPrecondition::UpdatedAt {value:expected} if crate::changes::same_timestamp(expected, value)) { Ok(()) } else { Err(conflict("This item changed upstream. Refresh and approve a new edit.")) }
}
fn field_input(value: &ForgeProjectValue) -> Result<Value> {
    Ok(match value {
        ForgeProjectValue::SingleSelect(value) => json!({"singleSelectOptionId":value}),
        ForgeProjectValue::Iteration(value) => json!({"iterationId":value}),
        ForgeProjectValue::Text(value) => json!({"text":value}),
        ForgeProjectValue::Date(value) => json!({"date":value}),
        ForgeProjectValue::Number(value) => json!({"number":value.parse::<serde_json::Number>().map_err(|_| input("Invalid project number."))?}),
    })
}
fn validate_move(value: &Value, source: &ForgeBoardListScope, target: &ForgeBoardListScope) -> Result<()> {
    if !in_list(value,source)? { return Err(conflict("The issue is no longer in the source list.")); }
    if let ForgeBoardListScope::Label {name} = target {
        // Scoped labels may implicitly remove another label. Reject any removal
        // outside the selected source, rather than widening the approved move.
        if let Some((prefix,_)) = name.split_once("::") {
            for label in array(&value["labels"])? {
                let label = label.as_str().ok_or_else(malformed)?;
                if label != name && label.split_once("::").is_some_and(|(p,_)| p == prefix) && !matches!(source,ForgeBoardListScope::Label {name} if name == label) { return Err(conflict("The target scoped label would remove an unrelated label.")); }
            }
        }
    }
    Ok(())
}

/// Builds one exact provider request. Only172's admitted journal dispatch sends it.
pub async fn prepare(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeBoardMutation, cancel: &CancellationToken) -> Result<ApiRequest> {
    checked_mutation(client,op,mutation)?;
    let native = repository(client,&op.context,cancel).await?;
    match mutation {
        ForgeBoardMutation::ProjectField {project_id,field,expected,value} => {
            let definition = definition(client,&op.context,&ForgeBoardId::Github {project_id:project_id.clone()},cancel).await?;
            let ForgeBoardDefinition::Github {can_update:true,fields,..} = definition else { return Err(inaccessible()); };
            if !fields.contains(field) { return Err(conflict("The project field or its options changed.")); }
            let item = project_item(client,op,project_id,cancel).await?;
            updated(op,&item.updated_at)?;
            if item.fields.iter().find(|v| v.field_id == field.id).map(|v| &v.value) != expected.as_ref() { return Err(conflict("The project field changed upstream.")); }
            let ForgeResourceId::GithubNode {node_id:item_id} = &op.target.resource else { return Err(input("Select a project item.")); };
            let mut input = json!({"projectId":project_id,"itemId":item_id,"fieldId":field.id});
            let document = if let Some(value) = value {
                input["value"] = field_input(value)?;
                "mutation NoliBoardField($input:UpdateProjectV2ItemFieldValueInput!){updateProjectV2ItemFieldValue(input:$input){projectV2Item{id}}}"
            } else { "mutation NoliClearBoardField($input:ClearProjectV2ItemFieldValueInput!){clearProjectV2ItemFieldValue(input:$input){projectV2Item{id}}}" };
            ApiRequest::graphql_mutation(document,json!({"input":input}),1)
        },
        ForgeBoardMutation::Move {board_id,source,target} => {
            let definition = definition(client,&op.context,&ForgeBoardId::Gitlab {board_id:board_id.clone()},cancel).await?;
            let ForgeBoardDefinition::Gitlab {can_update:true,scope,lists,..} = definition else { return Err(inaccessible()); };
            if !lists.contains(source) || !lists.contains(target) { return Err(conflict("A board list changed or is unavailable for this account and tier.")); }
            let observed = crate::issue_writes::observe(client,&op.context,&op.target,cancel).await?;
            updated(op,&observed.updated_at)?;
            let value = gitlab_issue(client,op,cancel).await?;
            updated(op,text(&value,"updated_at")?)?;
            if text(&value,"state")? != "opened" || !in_board(&value,&scope)? { return Err(conflict("The issue left the board scope.")); }
            validate_move(&value,&source.scope,&target.scope)?;
            let ForgeResourceId::Gitlab {number:Some(number),..} = &op.target.resource else { return Err(input("Select an issue.")); };
            // The native move applies list semantics, including tier-gated iterations.
            // It does not replace the entire label/assignee set or reorder the issue.
            ApiRequest::graphql_mutation("mutation NoliBoardMove($project:ID!,$iid:String!,$board:BoardID!,$source:ID!,$target:ID!){issueMoveList(input:{projectPath:$project,iid:$iid,boardId:$board,fromListId:$source,toListId:$target}){issue{id} errors}}",json!({"project":native.path,"iid":number,"board":format!("gid://gitlab/Board/{board_id}"),"source":source.id,"target":target.id}),1)
        },
    }
}

/// Read-only reconciliation. Absence is uncertainty, never permission to replay.
pub async fn reconcile(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeBoardMutation, cancel: &CancellationToken) -> Result<Option<ForgeBoardWriteEvidence>> {
    checked_mutation(client,op,mutation)?;
    repository(client,&op.context,cancel).await?;
    match mutation {
        ForgeBoardMutation::ProjectField {project_id,field,value,..} => {
            definition(client,&op.context,&ForgeBoardId::Github {project_id:project_id.clone()},cancel).await?;
            let item = project_item(client,op,project_id,cancel).await?;
            Ok((item.fields.iter().find(|v| v.field_id == field.id).map(|v| &v.value) == value.as_ref()).then(|| ForgeBoardWriteEvidence::ProjectField {project_id:project_id.clone(),field_id:field.id.clone(),value:value.clone()}))
        },
        ForgeBoardMutation::Move {board_id,source,target} => {
            let value = gitlab_issue(client,op,cancel).await?;
            // GitLab retains a source scope when crossing list kinds. Only a move
            // within one kind removes/replaces the source value.
            let same_kind = std::mem::discriminant(&source.scope) == std::mem::discriminant(&target.scope);
            Ok((in_list(&value,&source.scope)? != same_kind && in_list(&value,&target.scope)?).then(|| ForgeBoardWriteEvidence::Move {board_id:board_id.clone(),source:source.scope.clone(),target:target.scope.clone()}))
        },
    }
}
