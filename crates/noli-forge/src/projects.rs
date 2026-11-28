//! Account-scoped native project lifecycle. Preparation reads; the journal sends one request.
use noli_ui_api::*;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, mutations, origins::{RepositorySelector, resolve_repository}, resources::validate_handle, transport::{ApiRequest, ForgeRequester, MutationMethod, request_rest_page}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(s: &str) -> ForgeError { ForgeError::Input(s.into()) }
fn conflict(s: &str) -> ForgeError { ForgeError::Conflict(s.into()) }
fn malformed() -> ForgeError { ForgeError::Failed("Native project response is incomplete or invalid.".into()) }
fn denied() -> ForgeError { ForgeError::PermissionDenied("The selected account lacks permission in this repository, project owner or team.".into()) }
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> { v[key].as_str().ok_or_else(malformed) }
fn boolean(v: &Value, key: &str) -> Result<bool> { v[key].as_bool().ok_or_else(malformed) }
fn array(v: &Value) -> Result<&Vec<Value>> { v.as_array().ok_or_else(malformed) }
fn numeric(v: &Value) -> Result<String> { v.as_u64().filter(|v| *v > 0).map(|v| v.to_string()).ok_or_else(malformed) }
fn decimal(v: &str) -> bool { v.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == v) }
fn node(v: &str) -> bool { !v.is_empty() && v.len() <= 256 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-=".contains(&b)) }
fn bounded(v: &str, max: usize, empty: bool) -> bool { (empty || !v.trim().is_empty()) && v.len() <= max && !v.contains('\0') }
fn enc(v: &str) -> String { percent_encoding::utf8_percent_encode(v,percent_encoding::NON_ALPHANUMERIC).to_string() }
fn valid_owner(v: &ForgeProjectOwner) -> bool { node(&v.id) && bounded(&v.login,100,false) && v.login.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') }
fn valid_settings(v: &ForgeProjectSettings) -> bool { bounded(&v.title,256,false) && bounded(&v.description,1024,true) && bounded(&v.readme,65536,true) }
fn valid_snapshot(v: &ForgeProjectSnapshot) -> bool { node(&v.id) && decimal(&v.number) && valid_owner(&v.owner) && valid_settings(&v.settings) && v.updated_at.parse::<jiff::Timestamp>().is_ok() && v.repositories.len() <= 100 && v.teams.len() <= 100 && v.repositories.iter().chain(&v.teams).all(|v| node(v)) }
fn valid_item(v: &ForgeProjectItemSnapshot) -> bool { node(&v.id) && node(&v.project_id) && v.updated_at.parse::<jiff::Timestamp>().is_ok() && valid_project_item_fields(&v.fields) && valid_project_native_fields(&v.native_fields) && v.fields.len() + v.native_fields.len() <= 100 && match &v.content { ForgeProjectItemContent::Draft {id,title,body} => node(id) && bounded(title,256,false) && bounded(body,65536,true), ForgeProjectItemContent::Task {id,repository_id,title} => node(id) && node(repository_id) && bounded(title,65536,true), ForgeProjectItemContent::Redacted=>true } }
fn valid_board(v: &ForgeIssueBoardSettings) -> bool { valid_project_board_settings(v) }
fn valid_list(v: &ForgeIssueBoardListKind) -> bool { match v {ForgeIssueBoardListKind::Label(id) | ForgeIssueBoardListKind::Assignee(id) | ForgeIssueBoardListKind::Milestone(id) | ForgeIssueBoardListKind::Iteration(id) => decimal(id)} }
fn valid_field(v: &ForgeProjectField) -> bool { node(&v.id) && bounded(&v.name,256,false) && match &v.kind { ForgeProjectFieldKind::SingleSelect {options} | ForgeProjectFieldKind::Iteration {iterations:options} => options.len() <= 100 && options.iter().all(|v| node(&v.id) && bounded(&v.name,256,false)), _=>true } }
fn valid_new_field(v: &ForgeProjectNewFieldKind) -> bool { match v { ForgeProjectNewFieldKind::SingleSelect {options} => !options.is_empty() && options.len() <= 100 && options.iter().enumerate().all(|(i,v)| bounded(v,256,false) && !options[..i].contains(v)), _=>true } }
fn project_of(v: &ForgeProjectMutation) -> Option<&ForgeProjectSnapshot> {
    use ForgeProjectMutation::*;
    match v { Copy {source,..}=>Some(source), Edit {expected,..} | Template {expected,..} | Delete {expected} | RepositoryLink {expected,..} | TeamLink {expected,..}=>Some(expected), FieldCreate {project,..} | FieldDelete {project,..} | ItemAdd {project,..} | ItemCreate {project,..} | ItemArchive {project,..} | ItemDelete {project,..} | ItemEdit {project,..} | ItemField {project,..}=>Some(project), _=>None }
}
fn board_of(v: &ForgeProjectMutation) -> Option<&ForgeIssueBoardSnapshot> { use ForgeProjectMutation::*; match v {BoardEdit {expected,..} | BoardDelete {expected}=>Some(expected), ListCreate {board,..} | ListEdit {board,..} | ListDelete {board,..}=>Some(board), _=>None} }
pub fn validate(v: &ForgeProjectMutation) -> Result<()> {
    v.validate().map_err(input)?;
    if project_of(v).is_some_and(|v| !valid_snapshot(v)) || board_of(v).is_some_and(|v| !decimal(&v.id) || !valid_board(&v.settings)) || matches!(v,ForgeProjectMutation::FieldCreate {kind,..} if !valid_new_field(kind)) { return Err(input("Invalid approved project snapshot.")); }
    Ok(())
}
async fn get(client: &(impl ForgeRequester + ?Sized), request: ApiRequest, cancel: &CancellationToken) -> Result<Value> { let response = client.request(request,cancel).await?; if response.status != 200 {return Err(malformed());} response.json() }
async fn gql(client: &(impl ForgeRequester + ?Sized), document: &str, variables: Value, cancel: &CancellationToken) -> Result<Value> {
    let mut value = get(client,ApiRequest::graphql_query(document,variables,20)?,cancel).await?;
    if value.get("errors").is_some_and(|v| v.as_array().is_none_or(|v| !v.is_empty())) {return Err(denied());}
    value.get_mut("data").filter(|value| value.is_object()).map(Value::take).ok_or_else(malformed)
}
fn next(v: &Value) -> Result<Option<String>> { if boolean(&v["pageInfo"],"hasNextPage")? { let s = text(&v["pageInfo"],"endCursor")?; if !bounded(s,1024,false) || s.chars().any(char::is_control) {return Err(malformed());} Ok(Some(s.into())) } else {Ok(None)} }
fn single<T>(values: impl IntoIterator<Item=T>) -> Option<T> {let mut values = values.into_iter(); let first = values.next()?; if values.next().is_none() {Some(first)} else {None}}
fn complete(v: &Value) -> Result<()> { if boolean(&v["pageInfo"],"hasNextPage")? {Err(conflict("Project snapshot exceeds its collection bound. No partial snapshot can authorize a write."))} else {Ok(())} }
fn valid_cursor(v: &Option<String>) -> Result<()> { if v.as_ref().is_none_or(|v| bounded(v,1024,false) && !v.chars().any(char::is_control)) {Ok(())} else {Err(input("Invalid project cursor."))} }
fn owner(v: &Value) -> Result<ForgeProjectOwner> { let v = ForgeProjectOwner {id:text(v,"id")?.into(),login:text(v,"login")?.into(),kind:match text(v,"__typename")? {"User"=>ForgeProjectOwnerKind::User,"Organization"=>ForgeProjectOwnerKind::Organization,_=>return Err(malformed())}}; if !valid_owner(&v) {return Err(malformed());} Ok(v) }
const OWNER_FIELDS: &str = "__typename ... on User{id login} ... on Organization{id login}";
const PROJECT_FIELDS: &str = "id number title shortDescription readme public closed template updatedAt viewerCanUpdate owner{__typename ... on User{id login} ... on Organization{id login}} repositories(first:100){nodes{id} pageInfo{hasNextPage endCursor}} teams(first:100){nodes{id} pageInfo{hasNextPage endCursor}}";
const FIELD_FIELDS: &str = "__typename ... on ProjectV2Field{id name dataType updatedAt} ... on ProjectV2SingleSelectField{id name updatedAt options{id name}} ... on ProjectV2IterationField{id name updatedAt configuration{iterations{id title} completedIterations{id title}}}";
const ITEM_FIELDS: &str = "id updatedAt isArchived project{id} content{__typename ... on DraftIssue{id title body} ... on Issue{id title repository{id}} ... on PullRequest{id title repository{id}}} fieldValues(first:100){nodes{__typename ... on ProjectV2ItemFieldTextValue{text field{... on ProjectV2Field{id}}} ... on ProjectV2ItemFieldNumberValue{number field{... on ProjectV2Field{id}}} ... on ProjectV2ItemFieldDateValue{date field{... on ProjectV2Field{id}}} ... on ProjectV2ItemFieldSingleSelectValue{optionId field{... on ProjectV2SingleSelectField{id}}} ... on ProjectV2ItemFieldIterationValue{iterationId field{... on ProjectV2IterationField{id}}} ... on ProjectV2ItemFieldLabelValue{field{... on ProjectV2Field{id}} labels(first:100){nodes{id name} pageInfo{hasNextPage endCursor}}} ... on ProjectV2ItemFieldMilestoneValue{field{... on ProjectV2Field{id}} milestone{id title}} ... on ProjectV2ItemFieldPullRequestValue{field{... on ProjectV2Field{id}} pullRequests(first:100){nodes{id title} pageInfo{hasNextPage endCursor}}} ... on ProjectV2ItemFieldRepositoryValue{field{... on ProjectV2Field{id}} repository{id nameWithOwner}} ... on ProjectV2ItemFieldReviewerValue{field{... on ProjectV2Field{id}} reviewers(first:100){nodes{... on User{id login} ... on Team{id slug} ... on Mannequin{id login}} pageInfo{hasNextPage endCursor}}} ... on ProjectV2ItemFieldUserValue{field{... on ProjectV2Field{id}} users(first:100){nodes{id login} pageInfo{hasNextPage endCursor}}}} pageInfo{hasNextPage endCursor}}";
fn project(v: &Value) -> Result<ForgeProjectSnapshot> {
    let ids = |v: &Value| -> Result<Vec<String>> {complete(v)?; let mut ids = array(&v["nodes"])?.iter().map(|v| text(v,"id").map(str::to_owned)).collect::<Result<Vec<_>>>()?; ids.sort(); if ids.windows(2).any(|v| v[0] == v[1]) {return Err(malformed());} Ok(ids)};
    let result = ForgeProjectSnapshot {id:text(v,"id")?.into(),number:numeric(&v["number"])?,owner:owner(&v["owner"])?,settings:ForgeProjectSettings {title:text(v,"title")?.into(),description:if v["shortDescription"].is_null() {String::new()} else {text(v,"shortDescription")?.into()},readme:if v["readme"].is_null() {String::new()} else {text(v,"readme")?.into()},public:boolean(v,"public")?,closed:boolean(v,"closed")?,template:boolean(v,"template")?},updated_at:text(v,"updatedAt")?.into(),can_update:boolean(v,"viewerCanUpdate")?,repositories:ids(&v["repositories"])?,teams:ids(&v["teams"])?};
    if valid_snapshot(&result) {Ok(result)} else {Err(malformed())}
}
fn field(v: &Value) -> Result<ForgeProjectLifecycleField> {
    let updated_at = text(v,"updatedAt")?.to_owned(); if updated_at.parse::<jiff::Timestamp>().is_err() {return Err(malformed());}
    let kind = match text(v,"__typename")? {
        "ProjectV2SingleSelectField"=>ForgeProjectFieldKind::SingleSelect {options:array(&v["options"])?.iter().map(|v| Ok(ForgeBoardOption {id:text(v,"id")?.into(),name:text(v,"name")?.into()})).collect::<Result<_>>()?},
        "ProjectV2IterationField"=>{let mut iterations = Vec::new(); for key in ["iterations","completedIterations"] {for value in array(&v["configuration"][key])? {iterations.push(ForgeBoardOption {id:text(value,"id")?.into(),name:text(value,"title")?.into()});}} ForgeProjectFieldKind::Iteration {iterations}},
        "ProjectV2Field"=>match text(v,"dataType")? {"TEXT"=>ForgeProjectFieldKind::Text,"NUMBER"=>ForgeProjectFieldKind::Number,"DATE"=>ForgeProjectFieldKind::Date,data_type=>{let field = ForgeProjectLifecycleField::Native {id:text(v,"id")?.into(),name:text(v,"name")?.into(),data_type:data_type.into(),updated_at}; return if field.validate() {Ok(field)} else {Err(malformed())};}}, _=>return Err(malformed()),
    };
    let result = ForgeProjectField {id:text(v,"id")?.into(),name:text(v,"name")?.into(),kind}; if valid_field(&result) {Ok(ForgeProjectLifecycleField::Custom {field:result,updated_at})} else {Err(malformed())}
}
fn item_values(connection: &Value) -> Result<(Vec<ForgeProjectFieldValue>,Vec<ForgeProjectNativeFieldValue>)> {
    complete(connection)?; let mut fields = Vec::new(); let mut native = Vec::new();
    for value in array(&connection["nodes"])? {
        let field_id = text(&value["field"],"id")?.to_owned();
        let custom = match text(value,"__typename")? {
            "ProjectV2ItemFieldTextValue"=>Some(ForgeProjectValue::Text(text(value,"text")?.into())),
            "ProjectV2ItemFieldNumberValue"=>Some(ForgeProjectValue::Number(value["number"].as_number().ok_or_else(malformed)?.to_string())),
            "ProjectV2ItemFieldDateValue"=>Some(ForgeProjectValue::Date(text(value,"date")?.into())),
            "ProjectV2ItemFieldSingleSelectValue"=>Some(ForgeProjectValue::SingleSelect(text(value,"optionId")?.into())),
            "ProjectV2ItemFieldIterationValue"=>Some(ForgeProjectValue::Iteration(text(value,"iterationId")?.into())),
            "ProjectV2ItemFieldLabelValue" | "ProjectV2ItemFieldMilestoneValue" | "ProjectV2ItemFieldPullRequestValue" | "ProjectV2ItemFieldRepositoryValue" | "ProjectV2ItemFieldReviewerValue" | "ProjectV2ItemFieldUserValue"=>None,
            _=>return Err(ForgeError::Unsupported("This native project item field type is not supported by the deployment contract.".into())),
        };
        if let Some(value) = custom {fields.push(ForgeProjectFieldValue {field_id,value}); continue;}
        use ForgeProjectNativeFieldKind as K;
        let (kind,key,label,many) = match text(value,"__typename")? {"ProjectV2ItemFieldLabelValue"=>(K::Labels,"labels","name",true),"ProjectV2ItemFieldMilestoneValue"=>(K::Milestone,"milestone","title",false),"ProjectV2ItemFieldPullRequestValue"=>(K::PullRequests,"pullRequests","title",true),"ProjectV2ItemFieldRepositoryValue"=>(K::Repository,"repository","nameWithOwner",false),"ProjectV2ItemFieldReviewerValue"=>(K::Reviewers,"reviewers","login",true),"ProjectV2ItemFieldUserValue"=>(K::Users,"users","login",true),_=>return Err(malformed())};
        let mut nodes = Vec::new();
        if !value[key].is_null() {
            let values = if many {complete(&value[key])?; array(&value[key]["nodes"])?.as_slice()} else {std::slice::from_ref(&value[key])};
            for node in values {nodes.push(ForgeProjectNativeFieldNode {id:text(node,"id")?.into(),name:node[label].as_str().or_else(|| node["slug"].as_str()).ok_or_else(malformed)?.into()});}
        }
        nodes.sort_by(|a,b| a.id.cmp(&b.id)); native.push(ForgeProjectNativeFieldValue {field_id,kind,nodes});
    }
    fields.sort_by(|a,b| a.field_id.cmp(&b.field_id)); native.sort_by(|a,b| a.field_id.cmp(&b.field_id));
    if !valid_project_item_fields(&fields) || !valid_project_native_fields(&native) || fields.len() + native.len() > 100 || fields.iter().any(|field| native.iter().any(|v| v.field_id == field.field_id)) {return Err(malformed());}
    Ok((fields,native))
}
fn item(v: &Value) -> Result<ForgeProjectItemSnapshot> {
    let content = &v["content"];
    let content = match content["__typename"].as_str() {
        Some("DraftIssue")=>ForgeProjectItemContent::Draft {id:text(content,"id")?.into(),title:text(content,"title")?.into(),body:text(content,"body")?.into()},
        Some("Issue" | "PullRequest")=>ForgeProjectItemContent::Task {id:text(content,"id")?.into(),title:text(content,"title")?.into(),repository_id:text(&content["repository"],"id")?.into()},
        None if content.is_null()=>ForgeProjectItemContent::Redacted,
        _=>return Err(malformed()),
    };
    let (fields,native_fields) = item_values(&v["fieldValues"])?;
    let result = ForgeProjectItemSnapshot {id:text(v,"id")?.into(),project_id:text(&v["project"],"id")?.into(),updated_at:text(v,"updatedAt")?.into(),archived:boolean(v,"isArchived")?,content,fields,native_fields}; if valid_item(&result) {Ok(result)} else {Err(malformed())}
}
async fn repository(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<()> {
    if client.origin().id != context.repository.origin || client.origin().revision != context.origin_revision || client.origin().ca_policy != context.ca_policy || client.origin().provider != context.repository.id.provider() {return Err(conflict("Project deployment changed."));}
    if resolve_repository(client,RepositorySelector::Stable(context.repository.id.clone()),cancel).await?.repository.repository != context.repository {return Err(conflict("Project repository changed."));} Ok(())
}
async fn owners(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<(Vec<ForgeProjectOwner>,usize)> {
    let StableRepositoryId::Github {node_id,..} = &context.repository.id else {return Err(input("Project owners are a GitHub operation."));};
    let document = format!("query NoliProjectOwners($id:ID!){{viewer{{id login __typename}} node(id:$id){{... on Repository{{id owner{{{OWNER_FIELDS}}}}}}}}}");
    let data = gql(client,&document,json!({"id":node_id}),cancel).await?;
    if text(&data["node"],"id")? != node_id {return Err(conflict("Repository node identity changed."));}
    let mut result = vec![owner(&data["node"]["owner"])?]; let viewer = owner(&data["viewer"])?; let index = if let Some(index) = result.iter().position(|owner| owner == &viewer) {index} else {result.push(viewer); result.len()-1}; Ok((result,index))
}
async fn owner_scope(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, requested: &ForgeProjectOwner, write: bool, cancel: &CancellationToken) -> Result<()> {
    if !valid_owner(requested) {return Err(input("Invalid native project owner."));}
    let (allowed,viewer_index) = owners(client,context,cancel).await?; let viewer = &allowed[viewer_index];
    if !allowed.contains(requested) {return Err(denied());}
    if write && requested.kind == ForgeProjectOwnerKind::Organization {
        let value = get(client,ApiRequest::get(format!("orgs/{}/memberships/{}",enc(&requested.login),enc(&viewer.login))),cancel).await?;
        if text(&value,"state")? != "active" || !matches!(value["role"].as_str(),Some("admin" | "member")) {return Err(denied());}
    } else if write && requested.id != viewer.id {return Err(denied());}
    Ok(())
}
async fn observe_project(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, id: &str, cancel: &CancellationToken) -> Result<ForgeProjectSnapshot> {
    if !node(id) {return Err(input("Invalid project node ID."));}
    let document = format!("query NoliProject($id:ID!){{node(id:$id){{... on ProjectV2{{{PROJECT_FIELDS}}}}}}}");
    let data = gql(client,&document,json!({"id":id}),cancel).await?; let result = project(&data["node"])?;
    if result.id != id {return Err(malformed());}
    let (allowed,_) = owners(client,context,cancel).await?;
    let StableRepositoryId::Github {node_id,..} = &context.repository.id else {return Err(input("A GitHub repository is required."));};
    if !allowed.contains(&result.owner) && !result.repositories.contains(node_id) {return Err(denied());} Ok(result)
}
async fn project_page(client: &(impl ForgeRequester + ?Sized), owner: &ForgeProjectOwner, after: &Option<String>, closed: Option<bool>, cancel: &CancellationToken) -> Result<ForgeBoardPage<ForgeProjectSnapshot>> {
    valid_cursor(after)?;
    let owner_type = match owner.kind {ForgeProjectOwnerKind::User=>"User",ForgeProjectOwnerKind::Organization=>"Organization"};
    let document = format!("query NoliOwnerProjects($id:ID!,$after:String,$query:String){{node(id:$id){{... on {owner_type}{{projectsV2(first:50,after:$after,query:$query){{nodes{{{PROJECT_FIELDS}}} pageInfo{{hasNextPage endCursor}}}}}}}}}}");
    let data = gql(client,&document,json!({"id":owner.id,"after":after,"query":closed.map(|v| if v {"is:closed"} else {"is:open"})}),cancel).await?;
    let connection = &data["node"]["projectsV2"];
    let items = array(&connection["nodes"])?.iter().map(project).collect::<Result<Vec<_>>>()?;
    if items.iter().any(|v| &v.owner != owner || closed.is_some_and(|closed| v.settings.closed != closed)) {return Err(malformed());}
    Ok(ForgeBoardPage {items,next:next(connection)?,truncated:false})
}
fn collection_document(fields: bool) -> String {
    let (key, node_type, selection, archived) = if fields {
        ("fields", "ProjectV2FieldConfiguration", FIELD_FIELDS, "")
    } else {
        ("items", "ProjectV2Item", ITEM_FIELDS, ",archivedStates:[ARCHIVED,NOT_ARCHIVED]")
    };
    // Parse the full selection beside the operation, not beneath five connection
    // levels: the recursive GraphQL parser otherwise exhausts default debug stacks.
    format!("query NoliProjectCollection($id:ID!,$after:String){{node(id:$id){{... on ProjectV2{{id {key}(first:50,after:$after{archived}){{nodes{{...NoliProjectCollectionNode}} pageInfo{{hasNextPage endCursor}}}}}}}}}} fragment NoliProjectCollectionNode on {node_type} {{{selection}}}")
}

async fn collection(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, project_id: &str, after: &Option<String>, fields: bool, cancel: &CancellationToken) -> Result<ForgeProjectData> {
    valid_cursor(after)?;
    if !matches!(context.repository.id,StableRepositoryId::Github {..}) {return Err(input("A GitHub repository is required."));}
    let key = if fields {"fields"} else {"items"};
    let document = collection_document(fields);
    let data = gql(client,&document,json!({"id":project_id,"after":after}),cancel).await?;
    if text(&data["node"],"id")? != project_id {return Err(malformed());}
    let c = &data["node"][key];
    if fields {Ok(ForgeProjectData::Fields(ForgeBoardPage {items:array(&c["nodes"])?.iter().map(field).collect::<Result<_>>()?,next:next(c)?,truncated:false}))}
    else { let items = array(&c["nodes"])?.iter().map(item).collect::<Result<Vec<_>>>()?; if items.iter().any(|v| v.project_id != project_id) {return Err(malformed());} Ok(ForgeProjectData::Items(ForgeBoardPage {items,next:next(c)?,truncated:false})) }
}
fn board(v: &Value, project_id: &str) -> Result<ForgeIssueBoardSnapshot> {
    if numeric(&v["project"]["id"])? != project_id {return Err(malformed());}
    let optional = |key| if v[key].is_null() {Ok(None)} else {v[key]["id"].as_i64().map(|v| Some(v.to_string())).ok_or_else(malformed)};
    let mut labels = if v["labels"].is_null() {Vec::new()} else {array(&v["labels"])?.iter().map(|v| text(v,"name").map(str::to_owned)).collect::<Result<Vec<_>>>()?}; labels.sort();
    let result = ForgeIssueBoardSnapshot {id:numeric(&v["id"])?,settings:ForgeIssueBoardSettings {name:text(v,"name")?.into(),scope:ForgeGitlabBoardScope {labels,milestone_id:optional("milestone")?,assignee_id:optional("assignee")?,iteration_id:optional("iteration")?,weight:if v["weight"].is_null() || v["weight"].as_i64() == Some(-1) {None} else {Some(v["weight"].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(malformed)?)}},hide_backlog_list:boolean(v,"hide_backlog_list")?,hide_closed_list:boolean(v,"hide_closed_list")?}};
    if valid_board(&result.settings) {Ok(result)} else {Err(malformed())}
}
fn list(v: &Value) -> Result<Option<ForgeIssueBoardListSnapshot>> {
    let mut kinds = ["label","assignee","milestone","iteration"].into_iter().filter(|k| v[*k].is_object()); let first = kinds.next();
    if first.is_none() && matches!(v["list_type"].as_str(),Some("backlog" | "closed")) {return Ok(None);}
    if kinds.next().is_some() {return Err(malformed());}
    let kind = match first.ok_or_else(malformed)? {"label"=>ForgeIssueBoardListKind::Label(numeric(&v["label"]["id"])?),"assignee"=>ForgeIssueBoardListKind::Assignee(numeric(&v["assignee"]["id"])?),"milestone"=>ForgeIssueBoardListKind::Milestone(numeric(&v["milestone"]["id"])?),_=>ForgeIssueBoardListKind::Iteration(numeric(&v["iteration"]["id"])?) };
    let number = |key| match v.get(key) {None | Some(Value::Null)=>Ok(0),Some(v)=>v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(malformed)};
    let metric = match v["limit_metric"].as_str() {None | Some("")=>None,Some("issue_count")=>Some(ForgeIssueBoardLimitMetric::IssueCount),Some("issue_weights")=>Some(ForgeIssueBoardLimitMetric::IssueWeights),_=>return Err(malformed())};
    Ok(Some(ForgeIssueBoardListSnapshot {id:numeric(&v["id"])?,kind,settings:ForgeIssueBoardListSettings {position:number("position")?,limit_metric:metric,max_issue_count:number("max_issue_count")?,max_issue_weight:number("max_issue_weight")?}}))
}
fn gitlab_base(context: &ForgeCacheContext) -> Result<String> { match &context.repository.id {StableRepositoryId::Gitlab {project_id} if decimal(project_id)=>Ok(format!("projects/{project_id}/boards")),_=>Err(input("A GitLab repository is required."))} }
async fn observe_board(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, id: &str, cancel: &CancellationToken) -> Result<ForgeIssueBoardSnapshot> {if !decimal(id) {return Err(input("Invalid board ID."));} let result = board(&get(client,ApiRequest::get(format!("{}/{id}",gitlab_base(context)?)),cancel).await?,context.repository.id.provider_id())?; if result.id != id {return Err(malformed());} Ok(result)}
async fn available_labels(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<Vec<Value>> {
    let mut labels = Vec::new();
    for page in 1..=20 {
        let mut request = ApiRequest::get(format!("projects/{}/labels",context.repository.id.provider_id())); request.query.push(("include_ancestor_groups".into(),"true".into()));
        let result = request_rest_page::<Value>(client,request,"",page,50,cancel).await?; if result.truncated {return Err(conflict("Native label identity observation is incomplete."));} labels.extend(result.items);
        if result.next_page.is_none() {return Ok(labels);}
    }
    Err(conflict("Native label identity observation exceeds its bound."))
}
async fn list_labels(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, values: &mut [Value], cancel: &CancellationToken) -> Result<()> {
    if !values.iter().any(|v| v["label"].is_object() && v["label"]["id"].is_null()) {return Ok(());}
    let labels = available_labels(client,context,cancel).await?;
    for value in values {
        if value["label"].is_object() && value["label"]["id"].is_null() {
            let name = text(&value["label"],"name")?; let found = single(labels.iter().filter(|v| v["name"].as_str() == Some(name))).ok_or_else(|| conflict("List label identity is absent or ambiguous in the selected project."))?;
            numeric(&found["id"])?; value["label"]["id"] = found["id"].clone();
        }
    }
    Ok(())
}
async fn rest_collection(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, id: Option<&str>, page: u32, cancel: &CancellationToken) -> Result<ForgeProjectData> {
    if !(1..=20).contains(&page) || id.is_some_and(|v| !decimal(v)) {return Err(input("Invalid board page or ID."));}
    let mut path = gitlab_base(context)?; if let Some(id) = id {path = format!("{path}/{id}/lists");}
    let mut result = request_rest_page::<Value>(client,ApiRequest::get(path),"",page,50,cancel).await?;
    if id.is_some() {list_labels(client,context,&mut result.items,cancel).await?; Ok(ForgeProjectData::Lists(ForgeBoardPage {items:result.items.iter().map(list).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect(),next:result.next_page.map(|n| n.to_string()),truncated:result.truncated}))}
    else {Ok(ForgeProjectData::Boards(ForgeBoardPage {items:result.items.iter().map(|v| board(v,context.repository.id.provider_id())).collect::<Result<_>>()?,next:result.next_page.map(|n| n.to_string()),truncated:result.truncated}))}
}
pub async fn read(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, request: &ForgeProjectRead, cancel: &CancellationToken) -> Result<ForgeProjectData> {
    repository(client,context,cancel).await?;
    use ForgeProjectRead::*;
    let result = match request {
        Owners=>ForgeProjectData::Owners(owners(client,context,cancel).await?.0),
        Teams {owner,after}=> {
            owner_scope(client,context,owner,false,cancel).await?; valid_cursor(after)?; if owner.kind != ForgeProjectOwnerKind::Organization {return Err(input("Teams require an organization owner."));}
            let data = gql(client,"query NoliProjectTeams($id:ID!,$after:String){node(id:$id){... on Organization{id teams(first:50,after:$after){nodes{id databaseId slug organization{id login __typename}} pageInfo{hasNextPage endCursor}}}}}",json!({"id":owner.id,"after":after}),cancel).await?;
            let c = &data["node"]["teams"]; let items = array(&c["nodes"])?.iter().map(|v| Ok(ForgeProjectTeam {id:text(v,"id")?.into(),database_id:numeric(&v["databaseId"])?,slug:text(v,"slug")?.into(),organization:self::owner(&v["organization"])?})).collect::<Result<Vec<_>>>()?;
            if items.iter().any(|v| &v.organization != owner) {return Err(malformed());} ForgeProjectData::Teams(ForgeBoardPage {items,next:next(c)?,truncated:false})
        },
        Projects {owner,after,closed}=>{owner_scope(client,context,owner,false,cancel).await?; ForgeProjectData::Projects(project_page(client,owner,after,*closed,cancel).await?)},
        Project {project_id}=>ForgeProjectData::Project(observe_project(client,context,project_id,cancel).await?),
        Fields {project_id,after} | Items {project_id,after}=>{observe_project(client,context,project_id,cancel).await?; collection(client,context,project_id,after,matches!(request,Fields {..}),cancel).await?},
        Boards {page}=>rest_collection(client,context,None,*page,cancel).await?,
        Board {board_id}=>ForgeProjectData::Board(observe_board(client,context,board_id,cancel).await?),
        Lists {board_id,page}=>{observe_board(client,context,board_id,cancel).await?; rest_collection(client,context,Some(board_id),*page,cancel).await?},
    };
    validate_data(context,request,&result)?; Ok(result)
}
pub fn validate_data(context: &ForgeCacheContext, request: &ForgeProjectRead, result: &ForgeProjectData) -> Result<()> {
    let gh = context.repository.id.provider() == ForgeKind::Github;
    let page = |len:usize,next:&Option<String>,truncated:bool| -> Result<()> {valid_cursor(next)?; if len > 50 || truncated && next.is_some() {Err(malformed())} else {Ok(())}};
    let valid = match (request,result) {
        (ForgeProjectRead::Owners,ForgeProjectData::Owners(v))=>gh && !v.is_empty() && v.len() <= 2 && v.iter().all(valid_owner),
        (ForgeProjectRead::Teams {owner,..},ForgeProjectData::Teams(v))=>{page(v.items.len(),&v.next,v.truncated)?; gh && v.items.iter().all(|v| node(&v.id) && decimal(&v.database_id) && &v.organization == owner && valid_owner(&v.organization) && bounded(&v.slug,100,false))},
        (ForgeProjectRead::Projects {owner,closed,..},ForgeProjectData::Projects(v))=>{page(v.items.len(),&v.next,v.truncated)?; gh && v.items.iter().all(|v| valid_snapshot(v) && &v.owner == owner && closed.is_none_or(|closed| closed == v.settings.closed))},
        (ForgeProjectRead::Project {project_id},ForgeProjectData::Project(v))=>gh && &v.id == project_id && valid_snapshot(v),
        (ForgeProjectRead::Fields {..},ForgeProjectData::Fields(v))=>{page(v.items.len(),&v.next,v.truncated)?; gh && v.items.iter().all(ForgeProjectLifecycleField::validate)},
        (ForgeProjectRead::Items {project_id,..},ForgeProjectData::Items(v))=>{page(v.items.len(),&v.next,v.truncated)?; gh && v.items.iter().all(|v| valid_item(v) && &v.project_id == project_id)},
        (ForgeProjectRead::Boards {..},ForgeProjectData::Boards(v))=>{page(v.items.len(),&v.next,v.truncated)?; !gh && v.items.iter().all(|v| decimal(&v.id) && valid_board(&v.settings))},
        (ForgeProjectRead::Board {board_id},ForgeProjectData::Board(v))=>!gh && &v.id == board_id && decimal(&v.id) && valid_board(&v.settings),
        (ForgeProjectRead::Lists {..},ForgeProjectData::Lists(v))=>{page(v.items.len(),&v.next,v.truncated)?; !gh && v.items.iter().all(|v| decimal(&v.id) && valid_list(&v.kind))},
        _=>false,
    };
    if valid {Ok(())} else {Err(malformed())}
}

fn authority(client: &(impl ForgeRequester + ?Sized), identity: &ForgeMutationIdentity, operation: &ForgeProjectMutation) -> Result<()> {
    validate(operation)?; validate_handle(client.origin(),&identity.context,&identity.target)?;
    if identity.target.kind != ForgeResourceKind::Repository || !matches!(&identity.precondition,ForgeMutationPrecondition::Projects) || !matches!(&identity.payload,ForgeMutationPayload::Projects {operation:approved} if approved == operation) || mutations::payload_digest(&identity.payload)? != identity.payload_digest || identity.actor.origin != identity.context.repository.origin || identity.actor.account != identity.context.account || identity.actor.authorization_generation != identity.context.authorization_generation || identity.actor.binding_generation != identity.context.binding_generation || identity.actor.user_id.is_empty() {return Err(input("Project operation differs from its approved account, repository, payload or precondition."));}
    let id = match &identity.target.resource {ForgeResourceId::Github {id,..} | ForgeResourceId::Gitlab {id,..}=>id,_=>return Err(input("A native repository target is required."))};
    if id != identity.context.repository.id.provider_id() {return Err(input("Project target repository identity differs."));} Ok(())
}
async fn actor(client: &(impl ForgeRequester + ?Sized), identity: &ForgeMutationIdentity, cancel: &CancellationToken) -> Result<Value> {
    let viewer = get(client,ApiRequest::get("user"),cancel).await?;
    if numeric(&viewer["id"])? != identity.actor.user_id {return Err(denied());} Ok(viewer)
}
async fn gitlab_permission(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<()> {
    let value = get(client,ApiRequest::get(format!("projects/{}",context.repository.id.provider_id())),cancel).await?;
    if numeric(&value["id"])? != context.repository.id.provider_id() || value["archived"].as_bool() != Some(false) || !["project_access","group_access"].into_iter().any(|key| value["permissions"][key]["access_level"].as_u64().is_some_and(|v| v >= 15)) {return Err(denied());} Ok(())
}
async fn all_projects(client: &(impl ForgeRequester + ?Sized), owner: &ForgeProjectOwner, cancel: &CancellationToken) -> Result<Vec<ForgeProjectSnapshot>> {
    let mut values = Vec::new(); let mut after = None;
    for _ in 0..20 {let result = project_page(client,owner,&after,None,cancel).await?; values.extend(result.items); after = result.next; if after.is_none() {return Ok(values);}}
    Err(conflict("Owner projects exceed the complete observation bound."))
}
async fn all_fields_items(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, id: &str, fields: bool, cancel: &CancellationToken) -> Result<(Vec<ForgeProjectLifecycleField>,Vec<ForgeProjectItemSnapshot>)> {
    let mut field_values = Vec::new(); let mut item_values = Vec::new(); let mut after = None;
    for _ in 0..20 {
        match collection(client,context,id,&after,fields,cancel).await? {ForgeProjectData::Fields(v)=>{field_values.extend(v.items); after = v.next;},ForgeProjectData::Items(v)=>{item_values.extend(v.items); after = v.next;},_=>return Err(malformed())}
        if after.is_none() {return Ok((field_values,item_values));}
    }
    Err(conflict("Project collection exceeds the complete observation bound."))
}
async fn all_boards_lists(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, id: Option<&str>, cancel: &CancellationToken) -> Result<(Vec<ForgeIssueBoardSnapshot>,Vec<ForgeIssueBoardListSnapshot>)> {
    let mut boards = Vec::new(); let mut lists = Vec::new();
    for page in 1..=20 {
        let (next,truncated) = match rest_collection(client,context,id,page,cancel).await? {ForgeProjectData::Boards(v)=>{boards.extend(v.items); (v.next,v.truncated)},ForgeProjectData::Lists(v)=>{lists.extend(v.items); (v.next,v.truncated)},_=>return Err(malformed())};
        if truncated {return Err(conflict("Board collection is incomplete."));} if next.is_none() {return Ok((boards,lists));}
    }
    Err(conflict("Board collection exceeds the complete observation bound."))
}
fn same_project_snapshot(actual: &ForgeProjectSnapshot, expected: &ForgeProjectSnapshot) -> bool {
    let ForgeProjectSnapshot {id,number,owner,settings,updated_at,can_update,repositories,teams} = actual;
    id == &expected.id && number == &expected.number && owner == &expected.owner && settings == &expected.settings
        && crate::changes::same_timestamp(updated_at,&expected.updated_at) && can_update == &expected.can_update
        && repositories == &expected.repositories && teams == &expected.teams
}
fn same_field_snapshot(actual: &ForgeProjectLifecycleField, expected: &ForgeProjectLifecycleField) -> bool {
    use ForgeProjectLifecycleField::*;
    match (actual,expected) {
        (Custom {field:a,updated_at:at},Custom {field:b,updated_at:bt}) => a == b && crate::changes::same_timestamp(at,bt),
        (Native {id:a,name:an,data_type:ad,updated_at:at},Native {id:b,name:bn,data_type:bd,updated_at:bt}) => a == b && an == bn && ad == bd && crate::changes::same_timestamp(at,bt),
        _ => false,
    }
}
fn same_item_snapshot(actual: &ForgeProjectItemSnapshot, expected: &ForgeProjectItemSnapshot) -> bool {
    let ForgeProjectItemSnapshot {id,project_id,updated_at,archived,content,fields,native_fields} = actual;
    id == &expected.id && project_id == &expected.project_id && crate::changes::same_timestamp(updated_at,&expected.updated_at)
        && archived == &expected.archived && content == &expected.content && fields == &expected.fields && native_fields == &expected.native_fields
}
fn exact(matches: bool) -> Result<()> { if matches {Ok(())} else {Err(conflict("Native project state changed. Approve a fresh exact snapshot."))} }
fn absent(exists: bool) -> Result<()> {if exists {Err(conflict("A matching native destination already exists."))} else {Ok(())}}
fn mutation(name: &str, input_type: &str, input: Value, selection: &str) -> Result<ApiRequest> {
    let document = format!("mutation NoliProjectWrite($input:{input_type}!){{{name}(input:$input){{{selection}}}}}"); ApiRequest::graphql_mutation(&document,json!({"input":input}),20)
}
fn rest_mutation(method: MutationMethod, path: String, body: Value) -> Result<ApiRequest> {Ok(ApiRequest::mutation(method,path,if body.is_null() {None} else {Some(serde_json::to_vec(&body).map_err(|_| malformed())?)}))}
fn board_body(expected: &ForgeIssueBoardSettings, settings: &ForgeIssueBoardSettings) -> Value {
    let mut body = json!({});
    if expected.name != settings.name {body["name"] = json!(settings.name);}
    if expected.hide_backlog_list != settings.hide_backlog_list {body["hide_backlog_list"] = json!(settings.hide_backlog_list);}
    if expected.hide_closed_list != settings.hide_closed_list {body["hide_closed_list"] = json!(settings.hide_closed_list);}
    if expected.scope.labels != settings.scope.labels {body["labels"] = json!(settings.scope.labels.join(","));}
    if expected.scope.milestone_id != settings.scope.milestone_id {body["milestone_id"] = json!(settings.scope.milestone_id);}
    if expected.scope.assignee_id != settings.scope.assignee_id {body["assignee_id"] = json!(settings.scope.assignee_id);}
    if expected.scope.weight != settings.scope.weight {body["weight"] = json!(settings.scope.weight);}
    body
}
fn list_body(settings: &ForgeIssueBoardListSettings) -> Value {json!({"position":settings.position})}
async fn team_permission(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, team: &ForgeProjectTeam, viewer: &Value, cancel: &CancellationToken) -> Result<()> {
    owner_scope(client,context,&team.organization,true,cancel).await?;
    let native = get(client,ApiRequest::get(format!("teams/{}",team.database_id)),cancel).await?;
    if numeric(&native["id"])? != team.database_id || text(&native,"node_id")? != team.id || text(&native,"slug")? != team.slug || text(&native["organization"],"node_id")? != team.organization.id {return Err(denied());}
    let member = get(client,ApiRequest::get(format!("teams/{}/memberships/{}",team.database_id,enc(text(viewer,"login")?))),cancel).await?;
    if text(&member,"state")? != "active" || !matches!(member["role"].as_str(),Some("maintainer" | "member")) {return Err(denied());} Ok(())
}
async fn content_permission(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, id: &str, cancel: &CancellationToken) -> Result<()> {
    let StableRepositoryId::Github {node_id,..} = &context.repository.id else {return Err(input("A GitHub repository is required."));};
    let data = gql(client,"query NoliProjectContent($id:ID!){node(id:$id){__typename ... on Issue{id repository{id}} ... on PullRequest{id repository{id}}}}",json!({"id":id}),cancel).await?;
    if text(&data["node"],"id")? != id || !matches!(data["node"]["__typename"].as_str(),Some("Issue" | "PullRequest")) || text(&data["node"]["repository"],"id")? != node_id {return Err(denied());} Ok(())
}
fn field_value_input(value: &ForgeProjectValue) -> Result<Value> {
    Ok(match value {ForgeProjectValue::Text(v)=>json!({"text":v}),ForgeProjectValue::Number(v)=>json!({"number":v.parse::<serde_json::Number>().map_err(|_| input("Invalid project number."))?}),ForgeProjectValue::Date(v)=>json!({"date":v}),ForgeProjectValue::SingleSelect(v)=>json!({"singleSelectOptionId":v}),ForgeProjectValue::Iteration(v)=>json!({"iterationId":v})})
}
/// Re-observes every approved target and destination before the sole provider write.
pub async fn prepare(client: &(impl ForgeRequester + ?Sized), identity: &ForgeMutationIdentity, operation: &ForgeProjectMutation, cancel: &CancellationToken) -> Result<ApiRequest> {
    authority(client,identity,operation)?; repository(client,&identity.context,cancel).await?; let viewer = actor(client,identity,cancel).await?;
    let context = &identity.context;
    if let Some(expected) = project_of(operation) {
        let current = observe_project(client,context,&expected.id,cancel).await?; exact(same_project_snapshot(&current,expected))?;
        if !matches!(operation,ForgeProjectMutation::Copy {..}) && !current.can_update {return Err(denied());}
    }
    if let Some(expected) = board_of(operation) {exact(&observe_board(client,context,&expected.id,cancel).await? == expected)?;}
    use ForgeProjectMutation::*;
    if matches!(operation,BoardCreate {..} | BoardEdit {..} | BoardDelete {..} | ListCreate {..} | ListEdit {..} | ListDelete {..}) {gitlab_permission(client,context,cancel).await?;}
    match operation {
        Create {owner,title} | Copy {owner,title,..}=> {
            owner_scope(client,context,owner,true,cancel).await?;
            let owner_type = match owner.kind {ForgeProjectOwnerKind::User=>"User",ForgeProjectOwnerKind::Organization=>"Organization"};
            let document = format!("query NoliProjectOwnerPermission($id:ID!){{node(id:$id){{... on {owner_type}{{id viewerCanCreateProjects}}}}}}");
            let permission = gql(client,&document,json!({"id":owner.id}),cancel).await?;
            if text(&permission["node"],"id")? != owner.id || !boolean(&permission["node"],"viewerCanCreateProjects")? {return Err(denied());}
            absent(all_projects(client,owner,cancel).await?.iter().any(|v| v.settings.title == *title))?;
            if let Copy {source,source_fields,source_items,include_drafts,..} = operation {
                let fields = all_fields_items(client,context,&source.id,true,cancel).await?.0;
                exact(fields.len() == source_fields.len() && fields.iter().zip(source_fields).all(|(a,b)| same_field_snapshot(a,b)))?;
                let items = all_fields_items(client,context,&source.id,false,cancel).await?.1;
                exact(items.len() == source_items.len() && items.iter().zip(source_items).all(|(a,b)| same_item_snapshot(a,b)))?;
                mutation("copyProjectV2","CopyProjectV2Input",json!({"projectId":source.id,"ownerId":owner.id,"title":title,"includeDraftIssues":include_drafts}),"projectV2{id}")
            } else {mutation("createProjectV2","CreateProjectV2Input",json!({"ownerId":owner.id,"title":title}),"projectV2{id}")}
        },
        Edit {expected,settings}=>mutation("updateProjectV2","UpdateProjectV2Input",json!({"projectId":expected.id,"title":settings.title,"shortDescription":settings.description,"readme":settings.readme,"public":settings.public,"closed":settings.closed}),"projectV2{id}"),
        Template {expected,template}=>if *template {mutation("markProjectV2AsTemplate","MarkProjectV2AsTemplateInput",json!({"projectId":expected.id}),"projectV2{id}")} else {mutation("unmarkProjectV2AsTemplate","UnmarkProjectV2AsTemplateInput",json!({"projectId":expected.id}),"projectV2{id}")},
        Delete {expected}=>mutation("deleteProjectV2","DeleteProjectV2Input",json!({"projectId":expected.id}),"projectV2{id}"),
        FieldCreate {project,name,kind}=> {
            absent(all_fields_items(client,context,&project.id,true,cancel).await?.0.iter().any(|v| v.name() == name))?;
            let mut input = json!({"projectId":project.id,"name":name,"dataType":match kind {ForgeProjectNewFieldKind::Text=>"TEXT",ForgeProjectNewFieldKind::Number=>"NUMBER",ForgeProjectNewFieldKind::Date=>"DATE",ForgeProjectNewFieldKind::SingleSelect {..}=>"SINGLE_SELECT"}});
            if let ForgeProjectNewFieldKind::SingleSelect {options} = kind {input["singleSelectOptions"] = Value::Array(options.iter().map(|name| json!({"name":name,"color":"GRAY","description":""})).collect());}
            mutation("createProjectV2Field","CreateProjectV2FieldInput",input,"projectV2Field{... on ProjectV2Field{id} ... on ProjectV2SingleSelectField{id}}")
        },
        FieldDelete {project,expected}=>{let values = all_fields_items(client,context,&project.id,true,cancel).await?.0; exact(values.iter().find(|v| v.id() == expected.id()).is_some_and(|v| same_field_snapshot(v,expected)))?; mutation("deleteProjectV2Field","DeleteProjectV2FieldInput",json!({"fieldId":expected.id()}),"projectV2Field{... on ProjectV2Field{id} ... on ProjectV2SingleSelectField{id} ... on ProjectV2IterationField{id}}")},
        ItemAdd {project,content_id}=> {
            content_permission(client,context,content_id,cancel).await?;
            absent(all_fields_items(client,context,&project.id,false,cancel).await?.1.iter().any(|v| matches!(&v.content,ForgeProjectItemContent::Task {id,..} if id == content_id)))?;
            mutation("addProjectV2ItemById","AddProjectV2ItemByIdInput",json!({"projectId":project.id,"contentId":content_id}),"item{id}")
        },
        ItemCreate {project,title,body}=> {
            absent(all_fields_items(client,context,&project.id,false,cancel).await?.1.iter().any(|v| matches!(&v.content,ForgeProjectItemContent::Draft {title:t,body:b,..} if t == title && b == body)))?;
            mutation("addProjectV2DraftIssue","AddProjectV2DraftIssueInput",json!({"projectId":project.id,"title":title,"body":body}),"projectItem{id}")
        },
        ItemField {project,expected,field,value}=> {
            let fields = all_fields_items(client,context,&project.id,true,cancel).await?.0; exact(fields.iter().find(|v| v.id() == field.id()).is_some_and(|v| same_field_snapshot(v,field)))?;
            let items = all_fields_items(client,context,&project.id,false,cancel).await?.1; exact(items.iter().find(|v| v.id == expected.id).is_some_and(|v| same_item_snapshot(v,expected)))?;
            let mut input = json!({"projectId":project.id,"itemId":expected.id,"fieldId":field.id()});
            if let Some(value) = value {input["value"] = field_value_input(value)?; mutation("updateProjectV2ItemFieldValue","UpdateProjectV2ItemFieldValueInput",input,"projectV2Item{id}")}
            else {mutation("clearProjectV2ItemFieldValue","ClearProjectV2ItemFieldValueInput",input,"projectV2Item{id}")}
        },
        ItemArchive {project,expected,..} | ItemDelete {project,expected} | ItemEdit {project,expected,..}=> {
            let values = all_fields_items(client,context,&project.id,false,cancel).await?.1; exact(values.iter().find(|v| v.id == expected.id).is_some_and(|v| same_item_snapshot(v,expected)))?;
            match operation {
                ItemArchive {archived,..}=>if *archived {mutation("archiveProjectV2Item","ArchiveProjectV2ItemInput",json!({"projectId":project.id,"itemId":expected.id}),"item{id}")} else {mutation("unarchiveProjectV2Item","UnarchiveProjectV2ItemInput",json!({"projectId":project.id,"itemId":expected.id}),"item{id}")},
                ItemDelete {..}=>mutation("deleteProjectV2Item","DeleteProjectV2ItemInput",json!({"projectId":project.id,"itemId":expected.id}),"deletedItemId"),
                ItemEdit {title,body,..}=>{let ForgeProjectItemContent::Draft {id,..} = &expected.content else {return Err(input("Only draft title and body use project item-edit."));}; mutation("updateProjectV2DraftIssue","UpdateProjectV2DraftIssueInput",json!({"draftIssueId":id,"title":title,"body":body}),"draftIssue{id}")},
                _=>Err(malformed()),
            }
        },
        RepositoryLink {expected,repository_id,linked}=> {
            let StableRepositoryId::Github {node_id,..} = &context.repository.id else {return Err(input("A GitHub repository is required."));}; if repository_id != node_id {return Err(denied());}
            let data = gql(client,"query NoliProjectRepositoryPermission($id:ID!){node(id:$id){... on Repository{id viewerPermission isArchived}}}",json!({"id":node_id}),cancel).await?;
            if text(&data["node"],"id")? != node_id || !matches!(data["node"]["viewerPermission"].as_str(),Some("ADMIN" | "MAINTAIN" | "WRITE")) || boolean(&data["node"],"isArchived")? {return Err(denied());}
            if *linked {mutation("linkProjectV2ToRepository","LinkProjectV2ToRepositoryInput",json!({"projectId":expected.id,"repositoryId":node_id}),"repository{id}")} else {mutation("unlinkProjectV2FromRepository","UnlinkProjectV2FromRepositoryInput",json!({"projectId":expected.id,"repositoryId":node_id}),"repository{id}")}
        },
        TeamLink {expected,team,linked}=> {
            team_permission(client,context,team,&viewer,cancel).await?; absent(expected.teams.contains(&team.id) == *linked)?;
            if *linked {mutation("linkProjectV2ToTeam","LinkProjectV2ToTeamInput",json!({"projectId":expected.id,"teamId":team.id}),"team{id}")} else {mutation("unlinkProjectV2FromTeam","UnlinkProjectV2FromTeamInput",json!({"projectId":expected.id,"teamId":team.id}),"team{id}")}
        },
        BoardCreate {settings}=>{absent(all_boards_lists(client,context,None,cancel).await?.0.iter().any(|v| v.settings.name == settings.name))?; rest_mutation(MutationMethod::Post,gitlab_base(context)?,json!({"name":settings.name}))},
        BoardEdit {expected,settings}=> {
            if expected.settings.scope.labels != settings.scope.labels && !settings.scope.labels.is_empty() {
                let labels = available_labels(client,context,cancel).await?;
                for name in &settings.scope.labels {if labels.iter().filter(|v| v["name"].as_str() == Some(name)).count() != 1 {return Err(input("Board scope labels must already exist unambiguously in the selected project or its ancestor groups."));}}
            }
            if expected.settings.scope.assignee_id != settings.scope.assignee_id {if let Some(id) = &settings.scope.assignee_id {
                let user = get(client,ApiRequest::get(format!("projects/{}/members/all/{id}",context.repository.id.provider_id())),cancel).await?;
                if numeric(&user["id"])? != *id || user["state"].as_str() != Some("active") {return Err(denied());}
            }}
            if expected.settings.scope.milestone_id != settings.scope.milestone_id {if let Some(id) = settings.scope.milestone_id.as_ref().filter(|v| decimal(v)) {
                let mut found = false;
                for page in 1..=20 {let result = crate::metadata::read(client,context,&ForgeMetadataRead::Milestones {scope:ForgeMetadataScope::Repository,include_inherited:true,page,state:ForgeMetadataState::All},cancel).await?; let ForgeMetadataData::Milestones(values) = result else {return Err(malformed());}; if values.items.iter().any(|v| &v.id == id) {found = true; break;} if values.truncated {return Err(conflict("Board milestone membership observation is incomplete."));} if values.next_page.is_none() {break;}}
                if !found {return Err(input("Board milestone does not belong to the selected project or an observed ancestor group."));}
            }}
            rest_mutation(MutationMethod::Put,format!("{}/{}",gitlab_base(context)?,expected.id),board_body(&expected.settings,settings))
        },
        BoardDelete {expected}=>rest_mutation(MutationMethod::Delete,format!("{}/{}",gitlab_base(context)?,expected.id),Value::Null),
        ListCreate {board,kind}=> {
            absent(all_boards_lists(client,context,Some(&board.id),cancel).await?.1.iter().any(|v| &v.kind == kind))?;
            let body = match kind {ForgeIssueBoardListKind::Label(id)=>json!({"label_id":id}),ForgeIssueBoardListKind::Assignee(id)=>json!({"assignee_id":id}),ForgeIssueBoardListKind::Milestone(id)=>json!({"milestone_id":id}),ForgeIssueBoardListKind::Iteration(id)=>json!({"iteration_id":id})};
            rest_mutation(MutationMethod::Post,format!("{}/{}/lists",gitlab_base(context)?,board.id),body)
        },
        ListEdit {board,expected,..} | ListDelete {board,expected}=> {
            let values = all_boards_lists(client,context,Some(&board.id),cancel).await?.1; exact(values.iter().find(|v| v.id == expected.id) == Some(expected))?;
            let path = format!("{}/{}/lists/{}",gitlab_base(context)?,board.id,expected.id);
            if let ListEdit {settings,..} = operation {rest_mutation(MutationMethod::Put,path,list_body(settings))} else {rest_mutation(MutationMethod::Delete,path,Value::Null)}
        },
    }
}

/// Observes state only. Unknown or ambiguous outcomes never resend a mutation.
pub async fn reconcile(client: &(impl ForgeRequester + ?Sized), identity: &ForgeMutationIdentity, operation: &ForgeProjectMutation, cancel: &CancellationToken) -> Result<Option<ForgeProjectEvidence>> {
    authority(client,identity,operation)?; repository(client,&identity.context,cancel).await?; actor(client,identity,cancel).await?;
    let context = &identity.context;
    use ForgeProjectMutation::*;
    use ForgeProjectEvidence as E;
    let evidence = match operation {
        Create {owner,title} | Copy {owner,title,..}=> {
            owner_scope(client,context,owner,false,cancel).await?;
            let values = all_projects(client,owner,cancel).await?;
            let Some(snapshot) = single(values.into_iter().filter(|v| v.settings.title == *title)) else {return Ok(None);};
            if matches!(operation,Copy {..}) {
                let fields = all_fields_items(client,context,&snapshot.id,true,cancel).await?.0;
                let items = all_fields_items(client,context,&snapshot.id,false,cancel).await?.1;
                Some(E::CopiedProject {snapshot,fields,items})
            } else {Some(E::Project {snapshot})}
        },
        Delete {expected}=> {
            // A complete owner collection distinguishes deletion from a stale ID.
            let values = all_projects(client,&expected.owner,cancel).await?;
            let data = gql(client,"query NoliDeletedProject($id:ID!){node(id:$id){id}}",json!({"id":expected.id}),cancel).await?;
            (data["node"].is_null() && !values.iter().any(|v| v.id == expected.id)).then(|| E::DeletedProject {snapshot:expected.clone()})
        },
        Edit {expected,..} | Template {expected,..} | RepositoryLink {expected,..} | TeamLink {expected,..}=>Some(E::Project {snapshot:observe_project(client,context,&expected.id,cancel).await?}),
        FieldCreate {project,name,..}=> {
            observe_project(client,context,&project.id,cancel).await?;
            let values = all_fields_items(client,context,&project.id,true,cancel).await?.0;
            let Some(field) = single(values.into_iter().filter_map(|v| match v {ForgeProjectLifecycleField::Custom {field,..} if field.name == *name=>Some(field),_=>None})) else {return Ok(None);}; Some(E::Field {project_id:project.id.clone(),field})
        },
        FieldDelete {project,expected}=> {
            observe_project(client,context,&project.id,cancel).await?;
            let values = all_fields_items(client,context,&project.id,true,cancel).await?.0;
            (!values.iter().any(|v| v.id() == expected.id())).then(|| E::DeletedField {project_id:project.id.clone(),field:expected.clone()})
        },
        ItemAdd {project,..} | ItemCreate {project,..} | ItemArchive {project,..} | ItemDelete {project,..} | ItemEdit {project,..} | ItemField {project,..}=> {
            observe_project(client,context,&project.id,cancel).await?;
            let values = all_fields_items(client,context,&project.id,false,cancel).await?.1;
            if let ItemDelete {expected,..} = operation {(!values.iter().any(|v| v.id == expected.id)).then(|| E::DeletedItem {snapshot:expected.clone()})}
            else {
                single(values.into_iter().map(|snapshot| E::Item {snapshot}).filter(|e| e.matches(operation)))
            }
        },
        BoardCreate {..} | BoardEdit {..} | BoardDelete {..}=> {
            let values = all_boards_lists(client,context,None,cancel).await?.0;
            if let BoardDelete {expected} = operation {(!values.iter().any(|v| v.id == expected.id)).then(|| E::DeletedBoard {snapshot:expected.clone()})}
            else {single(values.into_iter().map(|snapshot| E::Board {snapshot}).filter(|e| e.matches(operation)))}
        },
        ListCreate {board,..} | ListEdit {board,..} | ListDelete {board,..}=> {
            observe_board(client,context,&board.id,cancel).await?;
            let values = all_boards_lists(client,context,Some(&board.id),cancel).await?.1;
            if let ListDelete {expected,..} = operation {(!values.iter().any(|v| v.id == expected.id)).then(|| E::DeletedList {board_id:board.id.clone(),snapshot:expected.clone()})}
            else {single(values.into_iter().filter(|snapshot| match operation {ListCreate {kind,..}=>snapshot.kind == *kind,ListEdit {expected,settings,..}=>snapshot.id == expected.id && snapshot.kind == expected.kind && snapshot.settings == *settings,_=>false})).map(|snapshot| E::List {board_id:board.id.clone(),snapshot})}
        },
    };
    Ok(evidence.filter(|e| e.matches(operation)))
}

#[cfg(test)]
mod tests;
