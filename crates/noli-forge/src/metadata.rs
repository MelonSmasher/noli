//! Native metadata requests. Every write is one approved request; reconciliation only reads.
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, mutations, origins::{RepositorySelector, parse_repository_response, repository_endpoint, resolve_repository}, resources::validate_handle, transport::{ApiRequest, ForgeRequester, MutationMethod, RestPage, request_rest_page, request_rest_page_with_limits}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn input(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn conflict(message: &str) -> ForgeError { ForgeError::Conflict(message.into()) }
fn malformed() -> ForgeError { ForgeError::Failed("Native metadata response is incomplete or invalid.".into()) }
fn denied() -> ForgeError { ForgeError::PermissionDenied("The account cannot change metadata in this native scope.".into()) }
fn enc(value: &str) -> String { percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string() }
fn integer(value: &str) -> Result<u64> { value.parse::<u64>().ok().filter(|v| *v > 0 && v.to_string() == value).ok_or_else(|| input("Native metadata IDs must be positive decimal strings.")) }
fn numeric(value: &Value) -> Result<String> { value.as_u64().filter(|v| *v > 0).map(|v| v.to_string()).ok_or_else(malformed) }
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> { value[key].as_str().ok_or_else(malformed) }
fn optional(value: &Value, key: &str) -> Result<Option<String>> { match value.get(key) { None | Some(Value::Null) => Ok(None), Some(Value::String(v)) => Ok(Some(v.clone())), _ => Err(malformed()) } }
async fn get(client: &(impl ForgeRequester + ?Sized), request: ApiRequest, cancel: &CancellationToken) -> Result<Value> {
    let response = client.request(request,cancel).await?;
    if response.status != 200 || response.truncation.is_some() { return Err(malformed()); }
    response.json()
}
struct Repository { github: bool, base: String, native: Value }
async fn repository(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<Repository> {
    if client.origin().id != context.repository.origin || client.origin().revision != context.origin_revision || client.origin().ca_policy != context.ca_policy { return Err(conflict("Metadata deployment changed. Refresh before continuing.")); }
    let selector = RepositorySelector::Stable(context.repository.id.clone());
    let value = get(client,ApiRequest::get(repository_endpoint(client.origin().provider,&selector)?),cancel).await?;
    let resolved = parse_repository_response(client.origin(),&selector,&value,0)?;
    if resolved.repository.repository != context.repository { return Err(conflict("Metadata repository changed.")); }
    let github = client.origin().provider == ForgeKind::Github;
    let base = if github {
        let (owner,name) = resolved.repository.path.split_once('/').filter(|(_,n)| !n.contains('/')).ok_or_else(malformed)?;
        format!("repos/{}/{}",enc(owner),enc(name))
    } else { format!("projects/{}",context.repository.id.provider_id()) };
    Ok(Repository {github,base,native:value})
}
/// The parent chain starts at the project response's namespace ID, never caller input.
async fn groups(client: &(impl ForgeRequester + ?Sized), repo: &Repository, cancel: &CancellationToken) -> Result<Vec<String>> {
    if repo.github || repo.native["namespace"]["kind"].as_str() != Some("group") { return Ok(Vec::new()); }
    let mut next = Some(numeric(&repo.native["namespace"]["id"])?);
    let mut result = Vec::new();
    while let Some(id) = next {
        if result.len() == 32 || result.contains(&id) { return Err(conflict("Native namespace ancestry is cyclic or exceeds its bound.")); }
        let group = get(client,ApiRequest::get(format!("groups/{id}")),cancel).await?;
        if numeric(&group["id"])? != id { return Err(conflict("Native group identity changed.")); }
        next = if group["parent_id"].is_null() { None } else { Some(numeric(&group["parent_id"])?) };
        result.push(id);
    }
    Ok(result)
}
fn scoped_base(repo: &Repository, scope: &ForgeMetadataScope, ancestors: &[String]) -> Result<String> {
    match scope {
        ForgeMetadataScope::Repository => Ok(repo.base.clone()),
        ForgeMetadataScope::GitlabGroup {group_id} => {
            integer(group_id)?;
            if repo.github || !ancestors.contains(group_id) { return Err(ForgeError::PermissionDenied("Metadata group is not an observed containing namespace of the selected repository.".into())); }
            Ok(format!("groups/{group_id}"))
        },
    }
}
fn allowed_scope(repo: &Repository, requested: &ForgeMetadataScope, actual: &ForgeMetadataScope, inherited: bool, ancestors: &[String]) -> Result<()> {
    if requested == actual { return Ok(()); }
    let ForgeMetadataScope::GitlabGroup {group_id} = actual else { return Err(malformed()); };
    let start = match requested { ForgeMetadataScope::Repository => 0, ForgeMetadataScope::GitlabGroup {group_id} => ancestors.iter().position(|v| v == group_id).ok_or_else(malformed)? + 1 };
    if !repo.github && inherited && ancestors[start..].contains(group_id) { Ok(()) } else { Err(conflict("Native metadata escaped its requested project or ancestor scope.")) }
}
fn collection(repo: &Repository, base: &str, kind: &str, inherited: bool) -> ApiRequest {
    let mut request = ApiRequest::get(format!("{base}/{kind}"));
    if !repo.github {
        request.query.push((if kind == "labels" {"include_ancestor_groups"} else {"include_ancestors"}.into(),inherited.to_string()));
        if base.starts_with("groups/") { request.query.push((if kind == "labels" {"include_descendant_groups"} else {"include_descendants"}.into(),"false".into())); }
        if kind == "labels" && base.starts_with("groups/") { request.query.push(("only_group_labels".into(),"true".into())); }
    }
    request
}
async fn scan(client: &(impl ForgeRequester + ?Sized), request: ApiRequest, cancel: &CancellationToken) -> Result<Vec<Value>> {
    let mut values = Vec::new();
    for page in 1..=100 {
        let result: RestPage<Value> = request_rest_page_with_limits(client,request.clone(),"",page,100,100,cancel).await?;
        if result.truncated { return Err(conflict("Metadata collection is incomplete. Refresh upstream before changing it.")); }
        values.extend(result.items);
        if result.next_page.is_none() { return Ok(values); }
    }
    Err(conflict("Metadata collection exceeds the native observation bound."))
}
fn color(value: &str) -> String { forge_metadata_color(value).unwrap_or(value).to_ascii_lowercase() }
fn label(value: &Value, scope: ForgeMetadataScope) -> Result<ForgeLabelSnapshot> {
    let priority = if matches!(scope,ForgeMetadataScope::GitlabGroup {..}) {None} else {match value.get("priority") { None | Some(Value::Null) => None, Some(v) => Some(v.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(malformed)?) }};
    let archived = match value.get("archived") { None => None, Some(v) => Some(v.as_bool().ok_or_else(malformed)?) };
    let fields = ForgeLabelFields {name:text(value,"name")?.into(),color:color(text(value,"color")?),description:optional(value,"description")?.unwrap_or_default(),priority};
    ForgeMetadataMutation::CreateLabel {scope:scope.clone(),fields:fields.clone()}.validate().map_err(input)?;
    Ok(ForgeLabelSnapshot {scope,id:numeric(&value["id"])?,fields,archived})
}
fn milestone(value: &Value, scope: ForgeMetadataScope, github: bool) -> Result<ForgeMilestoneSnapshot> {
    let state = text(value,"state")?;
    if !matches!(state,"open" | "active" | "closed") { return Err(malformed()); }
    Ok(ForgeMilestoneSnapshot {scope,id:numeric(&value["id"])?,number:numeric(&value[if github {"number"} else {"iid"}])?,fields:ForgeMilestoneFields {title:text(value,"title")?.into(),description:optional(value,"description")?.unwrap_or_default(),due_date:optional(value,if github {"due_on"} else {"due_date"})?,start_date:if github {None} else {optional(value,"start_date")?},closed:state == "closed"},updated_at:text(value,"updated_at")?.into(),web_url:text(value,if github {"html_url"} else {"web_url"})?.into()})
}
fn owner(value: &Value, context: &ForgeCacheContext, requested: &ForgeMetadataScope, repo: &Repository, inherited: bool, ancestors: &[String]) -> Result<ForgeMetadataScope> {
    let actual = if !value["group_id"].is_null() { ForgeMetadataScope::GitlabGroup {group_id:numeric(&value["group_id"])?} }
    else if numeric(&value["project_id"])? == context.repository.id.provider_id() { ForgeMetadataScope::Repository }
    else { return Err(conflict("Native metadata belongs to another project.")); };
    allowed_scope(repo,requested,&actual,inherited,ancestors)?;
    Ok(actual)
}
async fn labels(client: &(impl ForgeRequester + ?Sized), repo: &Repository, requested: &ForgeMetadataScope, inherited: bool, ancestors: &[String], values: Vec<Value>, cancel: &CancellationToken) -> Result<Vec<ForgeLabelSnapshot>> {
    // GitLab omits the owning group ID from label responses. Resolve ownership in
    // bounded group collections once per page, not one HTTP request per label.
    let mut ownership = std::collections::HashMap::new();
    if !repo.github && inherited && !values.is_empty() {
        let start = match requested { ForgeMetadataScope::Repository => 0, ForgeMetadataScope::GitlabGroup {group_id} => ancestors.iter().position(|v| v == group_id).ok_or_else(malformed)? + 1 };
        for id in &ancestors[start..] {
            for value in scan(client,collection(repo,&format!("groups/{id}"),"labels",false),cancel).await? {
                let native = numeric(&value["id"])?;
                if ownership.insert(native,ForgeMetadataScope::GitlabGroup {group_id:id.clone()}).is_some() { return Err(conflict("A native label has more than one owning group.")); }
            }
        }
    }
    let mut result = Vec::with_capacity(values.len());
    for value in values {
        let native = numeric(&value["id"])?;
        let actual = ownership.get(&native).cloned().unwrap_or_else(|| requested.clone());
        if !repo.github && matches!(actual,ForgeMetadataScope::Repository) && value["is_project_label"].as_bool() != Some(true) { return Err(conflict("Inherited label ownership could not be proven.")); }
        allowed_scope(repo,requested,&actual,inherited,ancestors)?;
        result.push(label(&value,actual)?);
    }
    Ok(result)
}
fn unique<T>(values: impl IntoIterator<Item = T>) -> Result<T> {
    let mut values = values.into_iter();
    let value = values.next().ok_or_else(|| input("Metadata identity is absent or ambiguous in this scope."))?;
    if values.next().is_some() { return Err(input("Metadata identity is absent or ambiguous in this scope.")); }
    Ok(value)
}
fn read_scope(read: &ForgeMetadataRead) -> (&ForgeMetadataScope,bool) {
    match read {
        ForgeMetadataRead::Labels {scope,include_inherited,..} | ForgeMetadataRead::Label {scope,include_inherited,..} | ForgeMetadataRead::Milestones {scope,include_inherited,..} | ForgeMetadataRead::Iterations {scope,include_inherited,..} | ForgeMetadataRead::Iteration {scope,include_inherited,..} => (scope,*include_inherited),
        ForgeMetadataRead::Milestone {scope,..} | ForgeMetadataRead::CloneSource {scope,..} | ForgeMetadataRead::CloneSources {scope,..} => (scope,false),
        ForgeMetadataRead::CloneRepository {..} => (&ForgeMetadataScope::Repository,false),
    }
}
fn source_context(context: &ForgeCacheContext, source: &StableRepositoryId) -> Result<ForgeCacheContext> {
    if source.provider() != context.repository.id.provider() { return Err(input("Clone source must use the selected native deployment and provider.")); }
    integer(source.provider_id())?;
    let mut result = context.clone(); result.repository.id = source.clone(); Ok(result)
}
pub async fn read(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, read: &ForgeMetadataRead, cancel: &CancellationToken) -> Result<ForgeMetadataData> {
    let cloned = match read {
        ForgeMetadataRead::CloneSources {source_repository,scope,page} => Some((source_context(context,source_repository)?, ForgeMetadataRead::Labels {scope:scope.clone(),include_inherited:false,page:*page})),
        ForgeMetadataRead::CloneSource {source_repository,scope,name} => Some((source_context(context,source_repository)?, ForgeMetadataRead::Label {scope:scope.clone(),name:name.clone(),include_inherited:false})),
        _ => None,
    };
    let (context, read) = cloned.as_ref().map_or((context,read), |(context,read)| (context,read));
    let repo = repository(client,context,cancel).await?;
    let (scope,inherited) = read_scope(read);
    let ancestors = if inherited || matches!(scope,ForgeMetadataScope::GitlabGroup {..}) || matches!(read,ForgeMetadataRead::Iterations {..} | ForgeMetadataRead::Iteration {..}) { groups(client,&repo,cancel).await? } else { Vec::new() };
    let base = scoped_base(&repo,scope,&ancestors)?;
    let data = match read {
        ForgeMetadataRead::Labels {page,..} => {
            let result: RestPage<Value> = request_rest_page(client,collection(&repo,&base,"labels",inherited),"",*page,50,cancel).await?;
            ForgeMetadataData::Labels(ForgeMetadataPage {items:labels(client,&repo,scope,inherited,&ancestors,result.items,cancel).await?,next_page:result.next_page,truncated:result.truncated})
        },
        ForgeMetadataRead::Label {name,..} => {
            if name.is_empty() || name.len() > 1024 { return Err(input("Invalid label name.")); }
            let values = scan(client,collection(&repo,&base,"labels",inherited),cancel).await?;
            let values = labels(client,&repo,scope,inherited,&ancestors,values,cancel).await?;
            ForgeMetadataData::Label(unique(values.into_iter().filter(|v| v.fields.name == *name))?)
        },
        ForgeMetadataRead::Milestones {page,state,..} => {
            let mut request = collection(&repo,&base,"milestones",inherited);
            if repo.github || *state != ForgeMetadataState::All { request.query.push(("state".into(),match state {ForgeMetadataState::All=>"all",ForgeMetadataState::Closed=>"closed",ForgeMetadataState::Open=>if repo.github {"open"} else {"active"}}.into())); }
            let result: RestPage<Value> = request_rest_page(client,request,"",*page,50,cancel).await?;
            let items = result.items.iter().map(|v| { let actual = if repo.github {scope.clone()} else {owner(v,context,scope,&repo,inherited,&ancestors)?}; milestone(v,actual,repo.github) }).collect::<Result<_>>()?;
            ForgeMetadataData::Milestones(ForgeMetadataPage {items,next_page:result.next_page,truncated:result.truncated})
        },
        ForgeMetadataRead::Milestone {id,..} => {
            integer(id)?;
            let value = get(client,ApiRequest::get(format!("{base}/milestones/{id}")),cancel).await?;
            let actual = if repo.github {scope.clone()} else {owner(&value,context,scope,&repo,false,&ancestors)?};
            let value = milestone(&value,actual,repo.github)?;
            if (if repo.github { &value.number } else { &value.id }) != id { return Err(conflict("Native milestone identity changed.")); }
            ForgeMetadataData::Milestone(value)
        },
        ForgeMetadataRead::Iterations {page,state,..} => {
            if repo.github { return Err(ForgeError::Unsupported("GitHub iterations are Projects fields, not repository iterations.".into())); }
            let request = iteration_request(&repo,&base,inherited,*state);
            let result: RestPage<Value> = request_rest_page(client,request,"",*page,50,cancel).await?;
            let items = result.items.iter().map(|v| iteration(v,iteration_owner(v,context,scope,&repo,inherited,&ancestors)?)).collect::<Result<_>>()?;
            ForgeMetadataData::Iterations(ForgeMetadataPage {items,next_page:result.next_page,truncated:result.truncated})
        },
        ForgeMetadataRead::Iteration {id,..} => {
            let wanted = integer(id)?;
            if repo.github { return Err(ForgeError::Unsupported("GitHub iterations are Projects fields, not repository iterations.".into())); }
            let values = scan(client,iteration_request(&repo,&base,inherited,ForgeIterationState::All),cancel).await?;
            let value = unique(values.into_iter().filter(|v| v["id"].as_u64() == Some(wanted)))?;
            ForgeMetadataData::Iteration(iteration(&value,iteration_owner(&value,context,scope,&repo,inherited,&ancestors)?)?)
        },
        ForgeMetadataRead::CloneRepository {path} => ForgeMetadataData::CloneRepository(resolve_repository(client,RepositorySelector::Path(path.clone()),cancel).await?.repository),
        ForgeMetadataRead::CloneSource {..} | ForgeMetadataRead::CloneSources {..} => return Err(input("Clone source must resolve to a native label read.")),
    };
    validate_data(context,read,&data)?;
    Ok(data)
}
fn iteration_owner(value: &Value, context: &ForgeCacheContext, scope: &ForgeMetadataScope, repo: &Repository, inherited: bool, ancestors: &[String]) -> Result<ForgeMetadataScope> {
    // Projects have group iterations even without ancestor expansion.
    let actual = owner(value,context,scope,repo,inherited || matches!(scope,ForgeMetadataScope::Repository),ancestors)?;
    if !inherited && matches!(scope,ForgeMetadataScope::Repository) && !matches!(&actual,ForgeMetadataScope::GitlabGroup {group_id} if ancestors.first() == Some(group_id)) { return Err(conflict("Iteration belongs to an unrequested ancestor.")); }
    Ok(actual)
}
fn iteration_request(repo: &Repository, base: &str, inherited: bool, state: ForgeIterationState) -> ApiRequest {
    let mut request = collection(repo,base,"iterations",inherited);
    request.query.push(("state".into(),match state {ForgeIterationState::Opened=>"opened",ForgeIterationState::Upcoming=>"upcoming",ForgeIterationState::Current=>"current",ForgeIterationState::Closed=>"closed",ForgeIterationState::All=>"all"}.into()));
    request
}
fn iteration(value: &Value, scope: ForgeMetadataScope) -> Result<ForgeIterationSnapshot> {
    Ok(ForgeIterationSnapshot {scope,id:numeric(&value["id"])?,number:numeric(&value["iid"])?,title:optional(value,"title")?,description:optional(value,"description")?,state:value["state"].as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| (1..=3).contains(v)).ok_or_else(malformed)?,start_date:optional(value,"start_date")?,due_date:optional(value,"due_date")?,updated_at:text(value,"updated_at")?.into(),web_url:text(value,"web_url")?.into()})
}

fn valid_scope(context: &ForgeCacheContext, requested: &ForgeMetadataScope, actual: &ForgeMetadataScope, inherited: bool) -> Result<()> {
    if let ForgeMetadataScope::GitlabGroup {group_id} = actual {
        integer(group_id)?;
        if context.repository.id.provider() != ForgeKind::Gitlab { return Err(malformed()); }
    }
    if requested == actual || inherited && matches!(actual,ForgeMetadataScope::GitlabGroup {..}) { Ok(()) } else { Err(malformed()) }
}
/// Cache adoption checks structure and the request partition without doing I/O.
/// Namespace ancestry was checked during native acquisition; cache keys bind context.
pub fn validate_data(context: &ForgeCacheContext, read: &ForgeMetadataRead, data: &ForgeMetadataData) -> Result<()> {
    let source = match read {ForgeMetadataRead::CloneSources {source_repository,..} | ForgeMetadataRead::CloneSource {source_repository,..} => Some(source_context(context,source_repository)?),_=>None};
    let context = source.as_ref().unwrap_or(context);
    let (requested,inherited) = read_scope(read);
    valid_scope(context,requested,requested,false)?;
    let label = |value: &ForgeLabelSnapshot| -> Result<()> {
        valid_scope(context,requested,&value.scope,inherited)?; integer(&value.id)?;
        ForgeMetadataMutation::CreateLabel {scope:value.scope.clone(),fields:value.fields.clone()}.validate().map_err(input)
    };
    let milestone = |value: &ForgeMilestoneSnapshot| -> Result<()> {
        valid_scope(context,requested,&value.scope,inherited)?; integer(&value.id)?; integer(&value.number)?;
        if value.updated_at.parse::<jiff::Timestamp>().is_err() { return Err(malformed()); }
        milestone_fields(context.repository.id.provider() == ForgeKind::Github,&value.fields)?;
        validate_web(context,&value.web_url)
    };
    let iteration = |value: &ForgeIterationSnapshot| -> Result<()> {
        valid_scope(context,requested,&value.scope,inherited || matches!(requested,ForgeMetadataScope::Repository))?; integer(&value.id)?; integer(&value.number)?;
        if context.repository.id.provider() != ForgeKind::Gitlab || !matches!(value.scope,ForgeMetadataScope::GitlabGroup {..}) || !(1..=3).contains(&value.state) || value.updated_at.parse::<jiff::Timestamp>().is_err() { return Err(malformed()); }
        for date in [&value.start_date,&value.due_date].into_iter().flatten() { date_value(date,false)?; }
        validate_web(context,&value.web_url)
    };
    match (read,data) {
        (ForgeMetadataRead::Labels {page,..} | ForgeMetadataRead::CloneSources {page,..},ForgeMetadataData::Labels(values)) => { valid_page(*page,values.items.len(),values.next_page,values.truncated)?; for value in &values.items {label(value)?;} },
        (ForgeMetadataRead::Label {name,..} | ForgeMetadataRead::CloneSource {name,..},ForgeMetadataData::Label(value)) if value.fields.name == *name => label(value)?,
        (ForgeMetadataRead::Milestones {page,state,..},ForgeMetadataData::Milestones(values)) => {
            valid_page(*page,values.items.len(),values.next_page,values.truncated)?;
            for value in &values.items { milestone(value)?; if (*state == ForgeMetadataState::Open && value.fields.closed) || (*state == ForgeMetadataState::Closed && !value.fields.closed) {return Err(malformed());} }
        },
        (ForgeMetadataRead::Milestone {id,..},ForgeMetadataData::Milestone(value)) if (if context.repository.id.provider() == ForgeKind::Github {&value.number} else {&value.id}) == id => milestone(value)?,
        (ForgeMetadataRead::Iterations {page,state,..},ForgeMetadataData::Iterations(values)) => {
            valid_page(*page,values.items.len(),values.next_page,values.truncated)?;
            for value in &values.items { iteration(value)?; if !match state {ForgeIterationState::All=>true,ForgeIterationState::Opened=>value.state != 3,ForgeIterationState::Upcoming=>value.state == 1,ForgeIterationState::Current=>value.state == 2,ForgeIterationState::Closed=>value.state == 3} {return Err(malformed());} }
        },
        (ForgeMetadataRead::Iteration {id,..},ForgeMetadataData::Iteration(value)) if value.id == *id => iteration(value)?,
        (ForgeMetadataRead::CloneRepository {path},ForgeMetadataData::CloneRepository(value)) => {
            if value.repository.origin != context.repository.origin || value.repository.id.provider() != context.repository.id.provider() || !value.path.eq_ignore_ascii_case(path) {return Err(malformed());}
            integer(value.repository.id.provider_id())?;
            repository_endpoint(context.repository.id.provider(),&RepositorySelector::Path(value.path.clone()))?;
            if matches!(&value.repository.id,StableRepositoryId::Github {node_id,..} if node_id.is_empty()) {return Err(malformed());}
            validate_web(context,&value.web_url)?;
        },
        _ => return Err(malformed()),
    }
    Ok(())
}
fn validate_web(context: &ForgeCacheContext, web: &str) -> Result<()> {
    let origin = url::Url::parse(&context.repository.origin.0).map_err(|_| malformed())?;
    let url = url::Url::parse(web).map_err(|_| malformed())?;
    if origin.origin() != url.origin() || !url.username().is_empty() || url.password().is_some() { return Err(malformed()); }
    Ok(())
}
fn valid_page(page: u32, len: usize, next: Option<u32>, _truncated: bool) -> Result<()> {
    if !(1..=20).contains(&page) || len > 50 || next.is_some_and(|v| v != page + 1 || v > 20) { return Err(malformed()); }
    Ok(())
}
fn date_value(value: &str, github: bool) -> Result<String> {
    if value.len() == 10 && value.parse::<jiff::civil::Date>().is_ok_and(|v| v.to_string() == value) { return Ok(if github {format!("{value}T00:00:00Z")} else {value.into()}); }
    if github { if let Ok(timestamp) = value.parse::<jiff::Timestamp>() { return Ok(timestamp.to_string()); } }
    Err(input("Milestone dates must be ISO dates, or RFC3339 due timestamps on GitHub."))
}
fn milestone_fields(github: bool, fields: &ForgeMilestoneFields) -> Result<ForgeMilestoneFields> {
    if github && fields.start_date.is_some() { return Err(input("GitHub milestones do not support start dates.")); }
    let mut fields = fields.clone();
    fields.due_date = fields.due_date.as_ref().map(|v| date_value(v,github)).transpose()?;
    fields.start_date = fields.start_date.as_ref().map(|v| date_value(v,false)).transpose()?;
    ForgeMetadataMutation::CreateMilestone {scope:ForgeMetadataScope::Repository,fields:fields.clone()}.validate().map_err(input)?;
    Ok(fields)
}
fn label_fields(repo: &Repository, scope: &ForgeMetadataScope, fields: &ForgeLabelFields) -> Result<ForgeLabelFields> {
    if (repo.github || matches!(scope,ForgeMetadataScope::GitlabGroup {..})) && fields.priority.is_some() { return Err(input("Label priority is only supported on GitLab project labels.")); }
    let raw = fields.color.strip_prefix('#').unwrap_or(&fields.color);
    if repo.github && (raw.len() != 6 || !raw.bytes().all(|v| v.is_ascii_hexdigit())) {return Err(input("GitHub label colors require six hexadecimal digits."));}
    let mut fields = fields.clone(); fields.color = color(&fields.color); Ok(fields)
}
fn mutation_scope(mutation: &ForgeMetadataMutation) -> &ForgeMetadataScope {
    match mutation {
        ForgeMetadataMutation::CreateLabel {scope,..} | ForgeMetadataMutation::CreateMilestone {scope,..} => scope,
        ForgeMetadataMutation::EditLabel {expected,..} | ForgeMetadataMutation::DeleteLabel {expected,..} => &expected.scope,
        ForgeMetadataMutation::EditMilestone {expected,..} | ForgeMetadataMutation::DeleteMilestone {expected,..} => &expected.scope,
        ForgeMetadataMutation::CloneLabel {destination,..} => destination,
    }
}
pub fn validate(mutation: &ForgeMetadataMutation) -> Result<()> { mutation.validate().map_err(input) }
fn authority(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeMetadataMutation) -> Result<()> {
    validate(mutation)?;
    validate_handle(client.origin(),&op.context,&op.target)?;
    if op.target.kind != ForgeResourceKind::Repository || !matches!(&op.precondition,ForgeMutationPrecondition::Metadata) || !matches!(&op.payload,ForgeMutationPayload::Metadata {mutation:approved} if approved == mutation) || mutations::payload_digest(&op.payload)? != op.payload_digest || op.actor.origin != op.context.repository.origin || op.actor.account != op.context.account || op.actor.authorization_generation != op.context.authorization_generation || op.actor.binding_generation != op.context.binding_generation || op.actor.user_id.is_empty() { return Err(input("Metadata operation differs from its approved account, repository, payload or precondition.")); }
    let id = match &op.target.resource {ForgeResourceId::Github {id,..} | ForgeResourceId::Gitlab {id,..} => id,_=>return Err(input("A native repository target is required."))};
    if id != op.context.repository.id.provider_id() { return Err(input("Metadata repository handle has a different native identity.")); }
    Ok(())
}
async fn permission(client: &(impl ForgeRequester + ?Sized), repo: &Repository, op: &ForgeMutationIdentity, scope: &ForgeMetadataScope, cancel: &CancellationToken) -> Result<()> {
    let allowed = if repo.github {
        ["triage","push","maintain","admin"].iter().any(|key| repo.native["permissions"][*key].as_bool() == Some(true)) && repo.native["archived"].as_bool() == Some(false)
    } else {
        match scope {
            ForgeMetadataScope::Repository => repo.native["archived"].as_bool() == Some(false) && ["project_access","group_access"].iter().any(|key| repo.native["permissions"][*key]["access_level"].as_u64().is_some_and(|level| level >= 15)),
            ForgeMetadataScope::GitlabGroup {group_id} => {
                integer(&op.actor.user_id)?;
                let member = get(client,ApiRequest::get(format!("groups/{group_id}/members/all/{}",op.actor.user_id)),cancel).await?;
                numeric(&member["id"])? == op.actor.user_id && member["access_level"].as_u64().is_some_and(|level| level >= 15)
            },
        }
    };
    if allowed {Ok(())} else {Err(denied())}
}
async fn current_labels(client: &(impl ForgeRequester + ?Sized), repo: &Repository, base: &str, scope: &ForgeMetadataScope, cancel: &CancellationToken) -> Result<Vec<ForgeLabelSnapshot>> {
    let values = scan(client,collection(repo,base,"labels",false),cancel).await?;
    labels(client,repo,scope,false,&[],values,cancel).await
}
async fn current_milestones(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, repo: &Repository, base: &str, scope: &ForgeMetadataScope, ancestors: &[String], cancel: &CancellationToken) -> Result<Vec<ForgeMilestoneSnapshot>> {
    let mut request = collection(repo,base,"milestones",false);
    if repo.github { request.query.push(("state".into(),"all".into())); }
    scan(client,request,cancel).await?.iter().map(|value| { let actual = if repo.github {scope.clone()} else {owner(value,context,scope,repo,false,ancestors)?}; milestone(value,actual,repo.github) }).collect()
}
fn label_body(repo: &Repository, scope: &ForgeMetadataScope, fields: &ForgeLabelFields, edit: bool) -> Value {
    let mut value = json!({"color":if repo.github {fields.color.clone()} else {format!("#{}",fields.color)},"description":fields.description});
    value[if edit {"new_name"} else {"name"}] = json!(fields.name);
    if !repo.github && matches!(scope,ForgeMetadataScope::Repository) { value["priority"] = json!(fields.priority); }
    value
}
fn milestone_body(repo: &Repository, fields: &ForgeMilestoneFields, edit: bool) -> Value {
    if repo.github { json!({"title":fields.title,"description":fields.description,"due_on":fields.due_date,"state":if fields.closed {"closed"} else {"open"}}) }
    else {
        let mut body = json!({"title":fields.title,"description":fields.description,"due_date":fields.due_date.as_deref().unwrap_or(""),"start_date":fields.start_date.as_deref().unwrap_or("")});
        if edit { body["state_event"] = json!(if fields.closed {"close"} else {"activate"}); }
        body
    }
}
fn same_milestone_snapshot(actual: &ForgeMilestoneSnapshot, expected: &ForgeMilestoneSnapshot) -> bool {
    let ForgeMilestoneSnapshot {scope,id,number,fields,updated_at,web_url} = actual;
    scope == &expected.scope && id == &expected.id && number == &expected.number && fields == &expected.fields
        && crate::changes::same_timestamp(updated_at,&expected.updated_at) && web_url == &expected.web_url
}

/// Re-observes exact snapshots and returns a single request for the approval executor.
pub async fn prepare(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeMetadataMutation, cancel: &CancellationToken) -> Result<ApiRequest> {
    authority(client,op,mutation)?;
    let repo = repository(client,&op.context,cancel).await?;
    let scope = mutation_scope(mutation);
    let needs_groups = matches!(scope,ForgeMetadataScope::GitlabGroup {..});
    let ancestors = if needs_groups {groups(client,&repo,cancel).await?} else {Vec::new()};
    let base = scoped_base(&repo,scope,&ancestors)?;
    permission(client,&repo,op,scope,cancel).await?;
    use ForgeMetadataMutation::*;
    use MutationMethod::{Post,Patch,Put,Delete};
    let (method,path,body) = match mutation {
        CreateLabel {fields,..} => {
            let fields = label_fields(&repo,scope,fields)?;
            if current_labels(client,&repo,&base,scope,cancel).await?.iter().any(|v| v.fields.name == fields.name) { return Err(conflict("A destination label with this name already exists.")); }
            (Post,format!("{base}/labels"),label_body(&repo,scope,&fields,false))
        },
        CloneLabel {source_repository,source,name,expected_destination,..} => {
            let source_context = source_context(&op.context,source_repository)?;
            let source_repo = repository(client,&source_context,cancel).await?;
            let source_ancestors = if matches!(source.scope,ForgeMetadataScope::GitlabGroup {..}) {groups(client,&source_repo,cancel).await?} else {Vec::new()};
            let source_base = scoped_base(&source_repo,&source.scope,&source_ancestors)?;
            if !current_labels(client,&source_repo,&source_base,&source.scope,cancel).await?.contains(source) { return Err(conflict("Clone source label changed. Approve a fresh source snapshot.")); }
            let mut fields = source.fields.clone(); fields.name = name.clone();
            if repo.github || matches!(scope,ForgeMetadataScope::GitlabGroup {..}) {fields.priority = None;}
            let fields = label_fields(&repo,scope,&fields)?;
            let values = current_labels(client,&repo,&base,scope,cancel).await?;
            match expected_destination {
                Some(expected) => {
                    if !values.contains(expected) {return Err(conflict("Forced clone destination changed. Approve a fresh destination snapshot."));}
                    if expected.fields == fields {return Err(input("Clone destination already has the source label fields."));}
                    let path = format!("{base}/labels/{}",if repo.github {enc(&expected.fields.name)} else {expected.id.clone()});
                    (if repo.github {Patch} else {Put},path,label_body(&repo,scope,&fields,true))
                },
                None => {
                    if values.iter().any(|v| v.fields.name == fields.name) {return Err(conflict("Destination label exists. Force requires its exact approved snapshot."));}
                    (Post,format!("{base}/labels"),label_body(&repo,scope,&fields,false))
                },
            }
        },
        EditLabel {expected,..} | DeleteLabel {expected,..} => {
            let values = current_labels(client,&repo,&base,scope,cancel).await?;
            if !values.contains(expected) { return Err(conflict("Label identity or fields changed. Approve a fresh snapshot.")); }
            let path = format!("{base}/labels/{}",if repo.github {enc(&expected.fields.name)} else {expected.id.clone()});
            if let EditLabel {fields,..} = mutation {
                let fields = label_fields(&repo,scope,fields)?;
                if fields == expected.fields { return Err(input("Label fields are unchanged after native normalization.")); }
                if values.iter().any(|v| v.id != expected.id && v.fields.name == fields.name) { return Err(conflict("A destination label with this name already exists.")); }
                (if repo.github {Patch} else {Put},path,label_body(&repo,scope,&fields,true))
            } else { (Delete,path,Value::Null) }
        },
        CreateMilestone {fields,..} => {
            let fields = milestone_fields(repo.github,fields)?;
            if !repo.github && fields.closed { return Err(input("GitLab creates active milestones. Close it with a separately approved edit.")); }
            if current_milestones(client,&op.context,&repo,&base,scope,&ancestors,cancel).await?.iter().any(|v| v.fields.title == fields.title) { return Err(conflict("A milestone with this title already exists.")); }
            (Post,format!("{base}/milestones"),milestone_body(&repo,&fields,false))
        },
        EditMilestone {expected,..} | DeleteMilestone {expected,..} => {
            let values = current_milestones(client,&op.context,&repo,&base,scope,&ancestors,cancel).await?;
            if !values.iter().any(|actual| same_milestone_snapshot(actual,expected)) { return Err(conflict("Milestone identity, revision or fields changed. Approve a fresh snapshot.")); }
            let path = format!("{base}/milestones/{}",if repo.github {&expected.number} else {&expected.id});
            if let EditMilestone {fields,..} = mutation {
                let fields = milestone_fields(repo.github,fields)?;
                if fields == milestone_fields(repo.github,&expected.fields)? {return Err(input("Milestone fields are unchanged after native normalization."));}
                if values.iter().any(|v| v.id != expected.id && v.fields.title == fields.title) { return Err(conflict("A milestone with this title already exists.")); }
                (if repo.github {Patch} else {Put},path,milestone_body(&repo,&fields,true))
            } else { (Delete,path,Value::Null) }
        },
    };
    let body = if body.is_null() {None} else {Some(serde_json::to_vec(&body).map_err(|_| malformed())?)};
    Ok(ApiRequest::mutation(method,path,body))
}
/// State evidence is not an event receipt. Missing or ambiguous observations never replay.
pub async fn reconcile(client: &(impl ForgeRequester + ?Sized), op: &ForgeMutationIdentity, mutation: &ForgeMetadataMutation, cancel: &CancellationToken) -> Result<Option<ForgeMetadataEvidence>> {
    authority(client,op,mutation)?;
    let repo = repository(client,&op.context,cancel).await?;
    let scope = mutation_scope(mutation);
    let ancestors = if matches!(scope,ForgeMetadataScope::GitlabGroup {..}) {groups(client,&repo,cancel).await?} else {Vec::new()};
    let base = scoped_base(&repo,scope,&ancestors)?;
    use ForgeMetadataMutation::*;
    match mutation {
        CreateLabel {fields,..} | EditLabel {fields,..} | CloneLabel {source:ForgeLabelSnapshot {fields,..},..} => {
            let mut fields = fields.clone();
            if let CloneLabel {name,..} = mutation { fields.name = name.clone(); if repo.github || matches!(scope,ForgeMetadataScope::GitlabGroup {..}) {fields.priority = None;} }
            let fields = label_fields(&repo,scope,&fields)?;
            let values = current_labels(client,&repo,&base,scope,cancel).await?;
            let mut matched = values.into_iter().filter(|v| v.fields == fields && match mutation {EditLabel {expected,..} | CloneLabel {expected_destination:Some(expected),..}=>v.id == expected.id && v.archived == expected.archived,_=>v.archived != Some(true)});
            let first = matched.next();
            if matched.next().is_some() {return Ok(None);}
            Ok(first.map(|snapshot| ForgeMetadataEvidence::Label {snapshot}))
        },
        DeleteLabel {expected,..} => {
            let values = current_labels(client,&repo,&base,scope,cancel).await?;
            Ok((!values.iter().any(|v| v.id == expected.id)).then(|| ForgeMetadataEvidence::DeletedLabel {snapshot:expected.clone()}))
        },
        CreateMilestone {fields,..} | EditMilestone {fields,..} => {
            let fields = milestone_fields(repo.github,fields)?;
            let values = current_milestones(client,&op.context,&repo,&base,scope,&ancestors,cancel).await?;
            let mut matched = values.into_iter().filter(|v| milestone_fields(repo.github,&v.fields).is_ok_and(|observed| observed == fields) && match mutation {EditMilestone {expected,..}=>v.id == expected.id && v.number == expected.number,_=>true});
            let first = matched.next(); if matched.next().is_some() {return Ok(None);}
            Ok(first.map(|snapshot| ForgeMetadataEvidence::Milestone {snapshot}))
        },
        DeleteMilestone {expected,..} => {
            let values = current_milestones(client,&op.context,&repo,&base,scope,&ancestors,cancel).await?;
            Ok((!values.iter().any(|v| v.id == expected.id)).then(|| ForgeMetadataEvidence::DeletedMilestone {snapshot:expected.clone()}))
        },
    }
}
