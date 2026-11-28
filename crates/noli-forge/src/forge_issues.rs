//! Native issue browsing. Provider URLs are checked observations, never request authority.
use noli_ui_api::*;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, origins::{RepositorySelector, resolve_repository}, resources::{resource_handle, validate_handle}, transport::{ApiRequest, ForgeRequester, NativeAccountEvidence, request_rest_page}};

fn invalid(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn malformed(message: &str) -> ForgeError { ForgeError::Failed(message.into()) }
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, ForgeError> { value.get(key).and_then(Value::as_str).ok_or_else(|| malformed("Native issue field is missing.")) }
fn valid_decimal(value: &str) -> bool { !value.is_empty() && value.len() <= 40 && !value.starts_with('0') && value.bytes().all(|byte| byte.is_ascii_digit()) }
fn valid_id(value: &Value) -> bool { value.as_u64().is_some_and(|number| number > 0) || value.as_str().is_some_and(valid_decimal) }
/// One rule for native and cached milestones: a native decimal identity, a title and a real canonical calendar day.
fn valid_milestone(value: &ForgeIssueMilestone) -> bool {
    valid_decimal(&value.id) && !value.title.is_empty()
        && value.due_date.as_deref().is_none_or(|date| date.parse::<jiff::civil::Date>().is_ok_and(|day| day.to_string() == date))
}
fn id(value: &Value, key: &str) -> Result<String, ForgeError> {
    let value = value.get(key).ok_or_else(|| malformed("Native issue identity is missing."))?;
    if !valid_id(value) { return Err(malformed("Invalid native issue identity.")); }
    value.as_u64().map(|value| value.to_string()).or_else(|| value.as_str().map(str::to_owned))
        .ok_or_else(|| malformed("Invalid native issue identity."))
}
fn time(value: &Value, key: &str) -> Result<i64, ForgeError> { crate::parse_time_ms(text(value,key)?).ok_or_else(|| malformed("Invalid native issue timestamp.")) }
fn user(value: &Value, provider: ForgeKind) -> Result<ForgeUser, ForgeError> {
    Ok(ForgeUser { id: id(value,"id")?, login: text(value,if provider == ForgeKind::Github {"login"} else {"username"})?.into(), display_name:value["name"].as_str().map(str::to_owned) })
}
fn optional_user(value: &Value, provider: ForgeKind) -> Result<Option<ForgeUser>, ForgeError> { if value.is_null() { Ok(None) } else { user(value,provider).map(Some) } }
fn encode(value: &str) -> String {
    const SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    percent_encoding::utf8_percent_encode(value, SEGMENT).to_string()
}

struct Repository { native: ForgeRepository, api: String, hierarchy_write: ForgeAccountPermission, hierarchy_role: ForgeAccountPermission }
async fn repository(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, cancel: &CancellationToken) -> Result<Repository, ForgeError> {
    let origin = client.origin();
    if context.repository.origin != origin.id || context.origin_revision != origin.revision || context.ca_policy != origin.ca_policy { return Err(invalid("Issue request deployment context changed.")); }
    let selector=RepositorySelector::Stable(context.repository.id.clone());
    let (resolved,hierarchy_write,hierarchy_role)=if origin.provider==ForgeKind::Github {
        // Preserve evidence from the existing stable repository request, not a second GET.
        let endpoint=crate::origins::repository_endpoint(origin.provider,&selector)?;
        let response=client.request(ApiRequest::get(endpoint),cancel).await?;
        if response.status!=200 || response.truncation.is_some() {return Err(malformed("Issue repository requires a complete bounded response."));}
        let value:Value=response.json()?;
        let elapsed=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_|malformed("System clock predates the Unix epoch."))?;
        let fetched_ms=i64::try_from(elapsed.as_millis()).map_err(|_|malformed("System clock is out of range."))?;
        (crate::origins::parse_repository_response(origin,&selector,&value,fetched_ms)?,github_hierarchy_repository_permission(&value,&response.headers),github_hierarchy_role(&value))
    } else {(resolve_repository(client,selector,cancel).await?,unknown_hierarchy_write(),unknown_hierarchy_write())};
    if resolved.repository.repository != context.repository { return Err(invalid("Native issue repository identity changed.")); }
    let api = match &context.repository.id {
        StableRepositoryId::Gitlab { project_id } => format!("projects/{project_id}"),
        StableRepositoryId::Github { .. } => {
            let (owner,name) = resolved.repository.path.split_once('/').filter(|(_, name)| !name.contains('/')).ok_or_else(|| malformed("Invalid GitHub repository path."))?;
            format!("repos/{}/{}",encode(owner),encode(name))
        },
    };
    Ok(Repository { native:resolved.repository, api, hierarchy_write, hierarchy_role })
}
fn web_destination(repository: &Repository, value: &str) -> Result<String, ForgeError> {
    let base = url::Url::parse(&repository.native.web_url).map_err(|_| malformed("Invalid native repository destination."))?;
    let url = url::Url::parse(value).map_err(|_| malformed("Invalid issue destination."))?;
    if base.origin() != url.origin() || !url.username().is_empty() || url.password().is_some()
        || !url.path().starts_with(&format!("{}/",base.path().trim_end_matches('/'))) {
        return Err(invalid("Issue destination leaves its native repository."));
    }
    Ok(value.into())
}
fn issue(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, repository: &Repository, value: &Value) -> Result<ForgeIssue, ForgeError> {
    let provider = client.origin().provider;
    let (number, web, native_id) = match provider {
        ForgeKind::Github => {
            if !value["pull_request"].is_null() { return Err(invalid("Issue search returned a pull request.")); }
            let mut base = url::Url::parse(&client.origin().rest_base).map_err(|_| invalid("Invalid API base."))?;
            base.set_path(&format!("{}/",base.path().trim_end_matches('/')));
            let expected = base.join(&repository.api).map_err(|_| malformed("Invalid repository API path."))?;
            if url::Url::parse(text(value,"repository_url")?).ok().as_ref() != Some(&expected) { return Err(invalid("Issue response belongs to another repository.")); }
            let number = id(value,"number")?;
            (number.clone(), text(value,"html_url")?, ForgeResourceId::Github { id:id(value,"id")?, node_id:Some(text(value,"node_id")?.into()), number:Some(number) })
        },
        ForgeKind::Gitlab => {
            if id(value,"project_id")? != context.repository.id.provider_id() { return Err(invalid("Issue response belongs to another project.")); }
            let number = id(value,"iid")?;
            (number.clone(), text(value,"web_url")?, ForgeResourceId::Gitlab { id:id(value,"id")?, number:Some(number) })
        },
    };
    let web = web_destination(repository,web)?;
    let handle = resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::Issue,native_id,web)?;
    let labels = value["labels"].as_array().ok_or_else(|| malformed("Issue labels are missing."))?.iter().map(|v| {
        if provider == ForgeKind::Github { text(v,"name") } else { v.as_str().ok_or_else(|| malformed("Invalid GitLab label.")) }.map(str::to_owned)
    }).collect::<Result<Vec<_>,_>>()?;
    let assignees = value["assignees"].as_array().ok_or_else(|| malformed("Issue assignees are missing."))?.iter().map(|v| user(v,provider)).collect::<Result<Vec<_>,_>>()?;
    let milestone = milestone(&value["milestone"],provider)?;
    let _ = number;
    Ok(ForgeIssue { handle, title:text(value,"title")?.into(), body:value[if provider == ForgeKind::Github {"body"} else {"description"}].as_str().map(str::to_owned), state:text(value,"state")?.into(), author:optional_user(&value[if provider == ForgeKind::Github {"user"} else {"author"}],provider)?, assignees, labels, milestone, created_ms:time(value,"created_at")?, updated_ms:time(value,"updated_at")?, confidential:value["confidential"].as_bool().unwrap_or(false), issue_type:value["issue_type"].as_str().map(str::to_owned) })
}
/// A due date is a calendar day: GitLab REST's `due_date`, or the date part of a timestamp in its own offset
/// (GitHub's `due_on` is the start of the chosen day in Pacific time, so its UTC date is that day).
fn due_date(raw: &str) -> Result<String, ForgeError> {
    let complete = (raw.len() == 10 && raw.parse::<jiff::civil::Date>().is_ok()) || raw.parse::<jiff::Timestamp>().is_ok();
    raw.get(..10).filter(|_| complete).and_then(|date| date.parse::<jiff::civil::Date>().ok()).map(|date| date.to_string()).ok_or_else(|| malformed("Invalid native milestone due date."))
}
fn milestone(value: &Value, provider: ForgeKind) -> Result<Option<ForgeIssueMilestone>, ForgeError> {
    if value.is_null() { return Ok(None); }
    let state = match (provider,text(value,"state")?) {
        (ForgeKind::Github,"open") | (ForgeKind::Gitlab,"active") => ForgeMilestoneState::Open,
        (_,"closed") => ForgeMilestoneState::Closed,
        _ => return Err(malformed("Unsupported native milestone state.")),
    };
    let due = &value[if provider == ForgeKind::Github {"due_on"} else {"due_date"}];
    let due_date = if due.is_null() { None } else { Some(due_date(due.as_str().ok_or_else(|| malformed("Invalid native milestone due date."))?)?) };
    let milestone = ForgeIssueMilestone { id:id(value,"id")?, title:text(value,"title")?.into(), state, due_date };
    if !valid_milestone(&milestone) { return Err(malformed("Invalid native milestone.")); }
    Ok(Some(milestone))
}
/// GitHub lists milestones with their issue counts over REST: one request per page.
/// GitLab's REST milestones have no counts, so one GraphQL query returns a page of project and
/// ancestor-group milestones with `stats`; page N walks N cursors. Neither reads any issue.
async fn milestones(client: &(impl ForgeRequester + ?Sized), repository: &Repository, state: ForgeMilestoneFilter, ordinal: u32, cancel: &CancellationToken) -> Result<ForgeIssuePage<ForgeMilestoneSummary>, ForgeError> {
    if !(1..=FORGE_ISSUE_MAX_PAGES).contains(&ordinal) { return Err(invalid("Milestone page exceeds its bound.")); }
    let count = |value: &Value| value.as_u64().and_then(|value| u32::try_from(value).ok()).ok_or_else(|| malformed("Invalid native milestone issue count."));
    if client.origin().provider == ForgeKind::Github {
        let mut request = ApiRequest::get(format!("{}/milestones",repository.api));
        let state = match state { ForgeMilestoneFilter::Open => "open", ForgeMilestoneFilter::Closed => "closed", ForgeMilestoneFilter::All => "all" };
        request.query = vec![("state".into(),state.into()),("sort".into(),"due_on".into()),("direction".into(),"asc".into())];
        let result = request_rest_page::<Value>(client,request,"",ordinal,FORGE_ISSUE_PAGE_SIZE,cancel).await?;
        let items = result.items.iter().map(|value| {
            let milestone = milestone(value,ForgeKind::Github)?.ok_or_else(|| malformed("Native milestone is missing."))?;
            let (open,closed) = (count(&value["open_issues"])?,count(&value["closed_issues"])?);
            Ok(ForgeMilestoneSummary { milestone, progress:Some(ForgeMilestoneProgress { total:open.checked_add(closed).ok_or_else(|| malformed("Invalid native milestone issue count."))?, closed }) })
        }).collect::<Result<Vec<_>,ForgeError>>()?;
        return Ok(ForgeIssuePage { items,next_page:result.next_page,truncated:result.truncated });
    }
    const QUERY: &str = "query NoliMilestones($path: ID!, $state: MilestoneStateEnum, $cursor: String) { project(fullPath: $path) { fullPath milestones(state: $state, includeAncestors: true, sort: DUE_DATE_ASC, first: 50, after: $cursor) { nodes { id title state dueDate stats { totalIssuesCount closedIssuesCount } } pageInfo { hasNextPage endCursor } } } }";
    let state = match state { ForgeMilestoneFilter::Open => Value::from("active"), ForgeMilestoneFilter::Closed => Value::from("closed"), ForgeMilestoneFilter::All => Value::Null };
    let mut cursor = Value::Null;
    let mut seen = std::collections::HashSet::new();
    for page in 1..=ordinal {
        let mut request = ApiRequest::graphql_query(QUERY,serde_json::json!({"path":repository.native.path,"state":state,"cursor":cursor}),2)?;
        request.max_bytes = 1024*1024;
        let response = client.request(request,cancel).await?;
        if response.status != 200 || response.truncation.is_some() { return Err(malformed("Milestones require a complete bounded response.")); }
        let mut body: Value = response.json()?;
        if body["errors"].as_array().is_some_and(|errors| !errors.is_empty()) { return Err(malformed("Milestone query returned GraphQL errors; partial data is not accepted.")); }
        let project = &mut body["data"]["project"];
        if project.is_null() { return Err(ForgeError::NotFound("The project is not visible to this account.".into())); }
        if project["fullPath"].as_str() != Some(repository.native.path.as_str()) { return Err(invalid("Milestone response belongs to another project.")); }
        let connection = &mut project["milestones"];
        let has_next = connection["pageInfo"]["hasNextPage"].as_bool().ok_or_else(|| malformed("Missing milestone page info."))?;
        let next = connection["pageInfo"]["endCursor"].as_str().map(str::to_owned);
        if has_next && next.as_deref().is_none_or(|value| value.is_empty() || value.len() > 16*1024) { return Err(malformed("Invalid milestone cursor.")); }
        // A continuation must make progress, including on the requested page that advertises the next one.
        if has_next && next.as_ref().is_some_and(|value| !seen.insert(value.clone())) { return Err(malformed("Milestone pagination repeated a cursor.")); }
        let Value::Array(nodes) = connection["nodes"].take() else { return Err(malformed("Missing milestone connection.")); };
        if nodes.len() > FORGE_ISSUE_PAGE_SIZE as usize { return Err(malformed("Milestone connection exceeds its bound.")); }
        if page == ordinal {
            let items = nodes.iter().map(|value| {
                let id = text(value,"id")?.strip_prefix("gid://gitlab/Milestone/").ok_or_else(|| malformed("Invalid native milestone identity."))?;
                let native = serde_json::json!({"id":id,"title":value["title"],"state":value["state"],"due_date":value["dueDate"]});
                let milestone = milestone(&native,ForgeKind::Gitlab)?.ok_or_else(|| malformed("Native milestone is missing."))?;
                let stats = &value["stats"];
                let progress = if stats.is_null() { None } else {
                    let (total,closed) = (count(&stats["totalIssuesCount"])?,count(&stats["closedIssuesCount"])?);
                    if closed > total { return Err(malformed("Invalid native milestone issue count.")); }
                    Some(ForgeMilestoneProgress { total, closed })
                };
                Ok(ForgeMilestoneSummary { milestone, progress })
            }).collect::<Result<Vec<_>,ForgeError>>()?;
            return Ok(ForgeIssuePage { items,next_page:(has_next && ordinal < FORGE_ISSUE_MAX_PAGES).then_some(ordinal+1),truncated:has_next && ordinal == FORGE_ISSUE_MAX_PAGES });
        }
        cursor = next.filter(|_| has_next).ok_or_else(|| invalid("Milestone page no longer exists."))?.into();
    }
    Err(invalid("Milestone page no longer exists."))
}
fn number<'a>(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, handle: &'a ForgeResourceHandle) -> Result<&'a str, ForgeError> {
    validate_handle(client.origin(),context,handle)?;
    if handle.kind != ForgeResourceKind::Issue { return Err(invalid("Select an issue handle.")); }
    match &handle.resource { ForgeResourceId::Github { number:Some(n),.. } | ForgeResourceId::Gitlab { number:Some(n),.. } => Ok(n), _ => Err(invalid("Issue handle has no native number.")) }
}

/// Location metadata is not authority. The server re-admits the selected account
/// to the returned repository before reading or accepting target issue content.
pub struct LocatedIssue {
    pub handle: ForgeResourceHandle,
    pub observation: Option<ForgeIssue>,
    /// GitLab's source issue `moved_to_id` proves an explicit cross-ID move.
    pub moved_from: Option<ForgeResourceHandle>,
}

async fn global_issue_location(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, handle: &ForgeResourceHandle, native_id: &str, cancel: &CancellationToken) -> Result<ForgeResourceHandle, ForgeError> {
    let (document, variables, pointer) = match &handle.resource {
        ForgeResourceId::Github { node_id: Some(node), .. } => (
            "query NoliIssueLocation($id:ID!){node(id:$id){... on Issue{id databaseId number url repository{id databaseId}}}}",
            serde_json::json!({"id":node}), "/data/node"),
        ForgeResourceId::Gitlab { .. } => (
            "query NoliIssueLocation($id:IssueID!){issue(id:$id){id iid webUrl project{id}}}",
            serde_json::json!({"id":format!("gid://gitlab/Issue/{native_id}")}), "/data/issue"),
        _ => return Err(ForgeError::Unsupported("Stable issue location requires a native global issue identity.".into())),
    };
    let mut request=ApiRequest::graphql_query(document,variables,2)?; request.max_bytes=16*1024;
    let response=client.request(request,cancel).await?;
    if response.status!=200 { return Err(malformed("Issue location requires a complete native response.")); }
    let body: Value=response.json()?;
    if let Some(errors)=body["errors"].as_array().filter(|errors| !errors.is_empty()) {
        fn code(error:&Value)->&str { error["extensions"]["code"].as_str().or_else(||error["type"].as_str()).unwrap_or("") }
        if errors.iter().any(|error|matches!(code(error),"FORBIDDEN"|"UNAUTHORIZED")) { return Err(ForgeError::PermissionDenied("The acting account cannot locate this issue.".into())); }
        if errors.iter().all(|error|code(error)=="NOT_FOUND") { return Err(ForgeError::NotFound("The native issue is unavailable.".into())); }
        return Err(malformed("Native issue location returned GraphQL errors; partial data is not accepted."));
    }
    let value=body.pointer(pointer).filter(|v| !v.is_null()).ok_or_else(|| ForgeError::NotFound("The native issue is unavailable.".into()))?;
    let (repository, resource, web)=match &handle.resource {
        ForgeResourceId::Github { node_id:Some(node), .. } => {
            if id(value,"databaseId")? != native_id || text(value,"id")? != node { return Err(invalid("Global lookup returned another issue.")); }
            (StableRepositoryId::Github {repository_id:id(&value["repository"],"databaseId")?,node_id:text(&value["repository"],"id")?.into()},
                ForgeResourceId::Github {id:native_id.into(),node_id:Some(node.clone()),number:Some(id(value,"number")?)},text(value,"url")?)
        },
        ForgeResourceId::Gitlab { .. } => {
            if text(value,"id")? != format!("gid://gitlab/Issue/{native_id}") { return Err(invalid("Global lookup returned another issue.")); }
            let project=text(&value["project"],"id")?.strip_prefix("gid://gitlab/Project/").ok_or_else(|| malformed("Invalid global project ID."))?;
            let project_id=id(&serde_json::json!({"id":project}),"id")?;
            (StableRepositoryId::Gitlab {project_id},ForgeResourceId::Gitlab {id:native_id.into(),number:Some(id(value,"iid")?)},text(value,"webUrl")?)
        },
        _ => return Err(invalid("Native issue identity changed.")),
    };
    resource_handle(client.origin(),&context.account,&repository,ForgeResourceKind::Issue,resource,web.into())
}

pub async fn locate_issue(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, handle: &ForgeResourceHandle, cancel: &CancellationToken) -> Result<LocatedIssue, ForgeError> {
    let ordinal=number(client,context,handle)?;
    match &handle.resource {
        ForgeResourceId::Github {id,..} => Ok(LocatedIssue {handle:global_issue_location(client,context,handle,id,cancel).await?,observation:None,moved_from:None}),
        ForgeResourceId::Gitlab {id:native_id,..} => {
            let repository=repository(client,context,cancel).await?;
            let mut request=ApiRequest::get(format!("{}/issues/{ordinal}",repository.api)); request.max_bytes=1024*1024;
            let response=client.request(request,cancel).await?;
            if response.status!=200 { return Err(malformed("Issue move observation requires a complete native response.")); }
            let body=response.json()?;
            if id(&body,"id")? != *native_id { return Err(invalid("Issue move source identity changed.")); }
            let source=issue(client,context,&repository,&body)?;
            if !source.handle.same_resource(handle) { return Err(invalid("Issue move source belongs to another resource.")); }
            if body["moved_to_id"].is_null() {
                Ok(LocatedIssue {handle:source.handle.clone(),observation:Some(source),moved_from:None})
            } else {
                let target_id=id(&body,"moved_to_id")?;
                if target_id==*native_id { return Err(malformed("Native issue move points to itself.")); }
                let target=global_issue_location(client,context,handle,&target_id,cancel).await?;
                Ok(LocatedIssue {handle:target,observation:None,moved_from:Some(handle.clone())})
            }
        },
        _ => Err(invalid("Issue location requires a native numeric identity.")),
    }
}

pub async fn read(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, read: &ForgeIssueRead, cancel: &CancellationToken) -> Result<ForgeIssueData, ForgeError> {
    let repository = repository(client,context,cancel).await?;
    let provider = client.origin().provider;
    match read {
        ForgeIssueRead::Incidents { read } => {
            if provider != ForgeKind::Gitlab { return Err(ForgeError::Unsupported("GitHub does not expose GitLab incidents.".into())); }
            let incident = |value: &Value| -> Result<ForgeIssue,ForgeError> {
                if value["issue_type"].as_str() != Some("incident") {return Err(invalid("The native resource is not an incident."));}
                issue(client,context,&repository,value)
            };
            let result = match read {
                ForgeIncidentRead::List {state,search,page} => {
                    if !["all","opened","closed"].contains(&state.as_str()) || search.len() > 1024 || !(1..=FORGE_ISSUE_MAX_PAGES).contains(page) {return Err(invalid("Incident filters or pagination exceed their bounds."));}
                    let mut request = ApiRequest::get(format!("{}/issues",repository.api));
                    request.query = vec![("issue_type".into(),"incident".into()),("scope".into(),"all".into()),("state".into(),state.clone()),("search".into(),search.clone())];
                    let page = request_rest_page::<Value>(client,request,"",*page,FORGE_ISSUE_PAGE_SIZE,cancel).await?;
                    ForgeIncidentData::List(ForgeIssuePage {items:page.items.iter().map(incident).collect::<Result<Vec<_>,_>>()?,next_page:page.next_page,truncated:page.truncated})
                },
                ForgeIncidentRead::Detail {handle} => {
                    let iid = number(client,context,handle)?;
                    let response = client.request(ApiRequest::get(format!("{}/issues/{iid}",repository.api)),cancel).await?;
                    if response.status != 200 {return Err(malformed("Incident detail requires a complete response."));}
                    let value = incident(&response.json()?)?;
                    if !value.handle.same_resource(handle) {return Err(invalid("Incident identity changed."));}
                    ForgeIncidentData::Detail(value)
                },
            };
            Ok(ForgeIssueData::Incidents(result))
        },
        ForgeIssueRead::GitlabFields {handle} => {
            if provider != ForgeKind::Gitlab {return Err(ForgeError::Unsupported("GitHub has no GitLab issue field or time tracking API.".into()));}
            let iid = number(client,context,handle)?;
            let response = client.request(ApiRequest::get(format!("{}/issues/{iid}",repository.api)),cancel).await?;
            let value:Value = response.json()?;
            if !issue(client,context,&repository,&value)?.handle.same_resource(handle) {return Err(invalid("Issue identity changed."));}
            let issue_type = match text(&value,"issue_type")? {"issue"=>ForgeGitlabIssueType::Issue,"incident"=>ForgeGitlabIssueType::Incident,_=>return Err(invalid("This issue type requires its typed work-item reader."))};
            let time_estimate = value["time_stats"]["time_estimate"].as_u64().ok_or_else(||malformed("Missing issue time estimate."))?;
            let total_time_spent = value["time_stats"]["total_time_spent"].as_i64().ok_or_else(||malformed("Missing issue spent time."))?;
            Ok(ForgeIssueData::GitlabFields(ForgeGitlabIssueObservation {handle:handle.clone(),issue_type,updated_at:text(&value,"updated_at")?.into(),confidential:value["confidential"].as_bool().ok_or_else(||malformed("Missing confidentiality."))?,due_date:value["due_date"].as_str().map(due_date).transpose()?,weight:if value["weight"].is_null() {None} else {Some(value["weight"].as_u64().and_then(|v|u32::try_from(v).ok()).ok_or_else(||malformed("Invalid issue weight."))?)},time_estimate,total_time_spent,epic_id:if value["epic"].is_null() {None} else {Some(id(&value["epic"],"id")?)}}))
        },
        ForgeIssueRead::List { query, page: ordinal } => {
            query.validate().map_err(invalid)?;
            let mut request;
            let pointer;
            match query {
                ForgeIssueQuery::Github { qualifiers } if provider == ForgeKind::Github => {
                    request = ApiRequest::get("search/issues");
                    // The provider result is also checked against the stable resolved repository.
                    let qualifiers = qualifiers.trim();
                    request.query.push(("q".into(),if qualifiers.is_empty() { format!("repo:{} is:issue",repository.native.path) } else { format!("({qualifiers}) repo:{} is:issue",repository.native.path) }));
                    // Without advanced search, GitHub treats the grouping parentheses as literal
                    // text: `(is:open)` matched 6 of 11,137 open rust-lang/rust issues.
                    request.query.push(("advanced_search".into(),"true".into()));
                    pointer = "/items";
                },
                ForgeIssueQuery::Gitlab { search,state,labels,milestone,assignee_id,author_id,confidential,order_by,sort } if provider == ForgeKind::Gitlab => {
                    request = ApiRequest::get(format!("{}/issues",repository.api));
                    request.query = vec![("scope".into(),"all".into()),("state".into(),state.clone()),("search".into(),search.clone()),("order_by".into(),order_by.clone()),("sort".into(),sort.clone())];
                    if !labels.is_empty() { request.query.push(("labels".into(),labels.join(","))); }
                    for (key,value) in [("milestone",milestone),("assignee_id",assignee_id),("author_id",author_id)] { if let Some(value) = value { request.query.push((key.into(),value.clone())); } }
                    if let Some(value) = confidential { request.query.push(("confidential".into(),value.to_string())); }
                    pointer = "";
                },
                _ => return Err(invalid("Issue filters belong to another forge provider.")),
            }
            let result = request_rest_page::<Value>(client,request,pointer,*ordinal,FORGE_ISSUE_PAGE_SIZE,cancel).await?;
            let items = result.items.iter().map(|v| issue(client,context,&repository,v)).collect::<Result<Vec<_>,_>>()?;
            Ok(ForgeIssueData::List(ForgeIssuePage { items,next_page:result.next_page,truncated:result.truncated }))
        },
        ForgeIssueRead::Detail { handle } => {
            let number = number(client,context,handle)?;
            let mut request = ApiRequest::get(format!("{}/issues/{number}",repository.api)); request.max_bytes = 1024*1024;
            let response = client.request(request,cancel).await?;
            if response.status != 200 { return Err(malformed("Issue detail requires a complete response.")); }
            let result = issue(client,context,&repository,&response.json()?)?;
            if !result.handle.same_resource(handle) { return Err(invalid("Issue native identity changed.")); }
            Ok(ForgeIssueData::Detail(result))
        },
        ForgeIssueRead::Lifecycle { handle } => crate::issue_writes::lifecycle(client,context,&repository.api,handle,cancel).await.map(ForgeIssueData::Lifecycle),
        ForgeIssueRead::GithubMetadata { handle } => crate::github_issue_fields::metadata(client,context,handle,cancel).await.map(ForgeIssueData::GithubMetadata),
        ForgeIssueRead::Metadata { kind, page:ordinal } => {
            let endpoint = match (provider,kind) { (_,ForgeIssueMetadataKind::Labels)=>"labels",(_,ForgeIssueMetadataKind::Milestones)=>"milestones",(ForgeKind::Github,ForgeIssueMetadataKind::Assignees)=>"assignees",(ForgeKind::Gitlab,ForgeIssueMetadataKind::Assignees)=>"members/all" };
            let result = request_rest_page::<Value>(client,ApiRequest::get(format!("{}/{endpoint}",repository.api)),"",*ordinal,FORGE_ISSUE_PAGE_SIZE,cancel).await?;
            let items = result.items.iter().map(|v| Ok(ForgeIssueFilterOption { id:id(v,"id")?,name:text(v,match kind { ForgeIssueMetadataKind::Labels=>"name",ForgeIssueMetadataKind::Milestones=>"title",ForgeIssueMetadataKind::Assignees=>if provider==ForgeKind::Github {"login"} else {"username"} })?.into(),description:v["description"].as_str().map(str::to_owned) })).collect::<Result<Vec<_>,ForgeError>>()?;
            Ok(ForgeIssueData::Metadata(ForgeIssuePage { items,next_page:result.next_page,truncated:result.truncated }))
        },
        ForgeIssueRead::Milestones { state, page:ordinal } => milestones(client,&repository,*state,*ordinal,cancel).await.map(ForgeIssueData::Milestones),
        ForgeIssueRead::Timeline { handle,stream,page:ordinal } => timeline(client,context,&repository,handle,*stream,*ordinal,cancel).await.map(ForgeIssueData::Timeline),
        ForgeIssueRead::Relations { handle,kind,page:ordinal } => relations(client,context,&repository,handle,*kind,*ordinal,cancel).await.map(ForgeIssueData::Relations),
    }
}

async fn timeline(client: &(impl ForgeRequester + ?Sized), context: &ForgeCacheContext, repository: &Repository, handle: &ForgeResourceHandle, stream:ForgeIssueTimelineStream, ordinal:u32, cancel:&CancellationToken) -> Result<ForgeIssuePage<ForgeIssueTimelineEntry>,ForgeError> {
    let number = number(client,context,handle)?;
    let github = client.origin().provider == ForgeKind::Github;
    let endpoint = match (github,stream) {
        (true,ForgeIssueTimelineStream::Discussion)=>"timeline",
        (true,_)=>return Err(ForgeError::Unsupported("GitHub includes events in its discussion timeline.".into())),
        (false,ForgeIssueTimelineStream::Discussion)=>"notes",
        (false,ForgeIssueTimelineStream::Labels)=>"resource_label_events",
        (false,ForgeIssueTimelineStream::Milestones)=>"resource_milestone_events",
        (false,ForgeIssueTimelineStream::State)=>"resource_state_events",
    };
    let mut request = ApiRequest::get(format!("{}/issues/{number}/{endpoint}",repository.api));
    if !github && stream==ForgeIssueTimelineStream::Discussion { request.query = vec![("sort".into(),"asc".into()),("order_by".into(),"created_at".into())]; }
    let result = request_rest_page::<Value>(client,request,"",ordinal,FORGE_ISSUE_PAGE_SIZE,cancel).await?;
    let mut items = Vec::with_capacity(result.items.len());
    for value in result.items {
        let event = if github { text(&value,"event")?.to_owned() }
            else if stream!=ForgeIssueTimelineStream::Discussion {value["action"].as_str().or_else(|| value["state"].as_str()).unwrap_or("changed").into()}
            else if value["system"].as_bool().unwrap_or(false) { "system".into() } else { "commented".into() };
        let author_key=if github {if event=="commented" {"user"} else {"actor"}} else if stream==ForgeIssueTimelineStream::Discussion {"author"} else {"user"};
        let author = optional_user(&value[author_key],client.origin().provider)?;
        let mut resource = None;
        let mut commit = None;
        if github && event == "cross-referenced" {
            let linked = &value["source"]["issue"];
            if !linked.is_null() {
                resource = Some(linked_handle(client,context,repository,linked,!linked["pull_request"].is_null(),cancel).await?);
            }
        }
        if let Some(sha) = value["commit_id"].as_str().or_else(|| value["sha"].as_str()) {
            if !(sha.len()==40 || sha.len()==64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(malformed("Invalid linked commit SHA.")); }
            // The commit API URL must refer to this exact native repository.
            let base = format!("{}/{}/commits/{sha}",client.origin().rest_base.trim_end_matches('/'),repository.api);
            if value["commit_url"].as_str().or_else(|| value["url"].as_str()) == Some(base.as_str()) {
                commit = Some(ForgeIssueCommitRef { repository:context.repository.clone(),sha:sha.into(),web_url:format!("{}/commit/{sha}",repository.native.web_url.trim_end_matches('/')) });
            }
        }
        let created_ms = if value["created_at"].is_string() {time(&value,"created_at")?}
            else if value["submitted_at"].is_string() {time(&value,"submitted_at")?}
            else {time(&value["committer"],"date")?};
        let native_id = if value["id"].is_u64() {id(&value,"id")?}
            else if let Some(node_id) = value["node_id"].as_str() {node_id.into()}
            else if let Some(sha) = value["sha"].as_str() {format!("{event}:{sha}")}
            else {return Err(malformed("Native timeline event has no identity."));};
        let body = value["body"].as_str().or_else(|| value["message"].as_str()).map(str::to_owned)
            .or_else(|| value["label"]["name"].as_str().map(|name| format!("Label: {name}")))
            .or_else(|| value["assignee"]["login"].as_str().map(|login| format!("Assignee: {login}")))
            .or_else(|| value["milestone"]["title"].as_str().map(|title| format!("Milestone: {title}")));
        items.push(ForgeIssueTimelineEntry { id:native_id,event,body,author,created_ms,resource,commit });
    }
    Ok(ForgeIssuePage { items,next_page:result.next_page,truncated:result.truncated })
}

async fn linked_handle(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,current:&Repository,value:&Value,review:bool,cancel:&CancellationToken)->Result<ForgeResourceHandle,ForgeError> {
    let github = client.origin().provider==ForgeKind::Github;
    let mut related_context = context.clone();
    let target;
    let repository = if github {
        let raw = text(value,"repository_url")?;
        let prefix = format!("{}/repos/",client.origin().rest_base.trim_end_matches('/'));
        let path = raw.strip_prefix(&prefix).filter(|path| path.split('/').count()==2 && !path.contains(['?','#','%']))
            .ok_or_else(|| invalid("Linked issue leaves the configured repository API."))?;
        if path == current.native.path { current } else {
            let resolved = resolve_repository(client,RepositorySelector::Path(path.into()),cancel).await?;
            related_context.repository = resolved.repository.repository.clone();
            target = Repository {native:resolved.repository,api:format!("repos/{path}"),hierarchy_write:unknown_hierarchy_write(),hierarchy_role:unknown_hierarchy_write()}; &target
        }
    } else {
        let project_id = id(value,"project_id").or_else(|_| id(value,"target_project_id"))?;
        if project_id == context.repository.id.provider_id() { current } else {
            let resolved = resolve_repository(client,RepositorySelector::Stable(StableRepositoryId::Gitlab {project_id:project_id.clone()}),cancel).await?;
            related_context.repository=resolved.repository.repository.clone();
            target=Repository {native:resolved.repository,api:format!("projects/{project_id}"),hierarchy_write:unknown_hierarchy_write(),hierarchy_role:unknown_hierarchy_write()}; &target
        }
    };
    let native = if github { ForgeResourceId::Github {id:id(value,"id")?,node_id:Some(text(value,"node_id")?.into()),number:Some(id(value,"number")?)} }
        else {ForgeResourceId::Gitlab {id:id(value,"id")?,number:Some(id(value,"iid")?)}};
    resource_handle(client.origin(),&context.account,&related_context.repository.id,if review {ForgeResourceKind::Review} else {ForgeResourceKind::Issue},native,web_destination(repository,text(value,if github {"html_url"} else {"web_url"})?)?)
}

fn unknown_hierarchy_write()->ForgeAccountPermission {
    ForgeAccountPermission::Unknown {reason:"Hierarchy write permission is not confirmed by this provider.".into()}
}

// adminParentLink resolves Ability.allowed? for the current user, not token scopes.
// https://gitlab.com/gitlab-org/gitlab/-/blob/master/app/graphql/types/permission_types/base_permission_type.rb
// https://gitlab.com/gitlab-org/gitlab/-/blob/master/app/services/work_items/parent_links/base_service.rb
async fn hierarchy_write_permission(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,ability:Option<bool>,cancel:&CancellationToken)->Result<ForgeAccountPermission,ForgeError> {
    match ability {
        Some(false)=>return Ok(ForgeAccountPermission::Denied {reason:"This account cannot add child issues to this parent.".into()}),
        None=>return Ok(unknown_hierarchy_write()),
        Some(true)=>{},
    }
    let denied=||ForgeAccountPermission::Denied {reason:"This GitLab token does not have the verified api scope required to add child issues.".into()};
    let valid_scope=|scope:&str| !scope.is_empty() && scope.len()<=128 && scope.bytes().all(|byte|byte.is_ascii_alphanumeric() || byte==b'_');
    match client.native_account_evidence(context)? {
        Some(NativeAccountEvidence::Unknown)=>return Ok(unknown_hierarchy_write()),
        Some(NativeAccountEvidence::Verified(account))=>{
            let scopes=&account.scopes;
            if scopes.is_empty() || scopes.len()>64 || scopes.iter().any(|scope| !valid_scope(scope)) {return Ok(unknown_hierarchy_write());}
            return Ok(if scopes.iter().any(|scope|scope=="api") {ForgeAccountPermission::Allowed} else {denied()});
        },
        None=>{},
    }
    // Bare native issue-write consumers have no durable account snapshot. Prove
    // the current PAT grant through the existing REST convention, never a write
    // probe, role, requested scope or GraphQL ability. OAuth cannot use PAT self.
    let mut request=ApiRequest::get("personal_access_tokens/self");request.max_bytes=64*1024;
    let response=match client.request(request,cancel).await {
        Ok(response)=>response,
        Err(ForgeError::PermissionDenied(_)|ForgeError::NotFound(_)|ForgeError::Unsupported(_))=>return Ok(unknown_hierarchy_write()),
        Err(error)=>return Err(error),
    };
    if response.status!=200 || response.truncation.is_some() {return Ok(unknown_hierarchy_write());}
    let token:Value=match response.json() {Ok(token)=>token,Err(_)=>return Ok(unknown_hierarchy_write())};
    if token["id"].as_u64().is_none_or(|id|id==0) || token["user_id"].as_u64().is_none_or(|id|id==0)
        || token["active"].as_bool()!=Some(true) || token["revoked"].as_bool()!=Some(false) {return Ok(unknown_hierarchy_write());}
    let Some(scopes)=token["scopes"].as_array() else {return Ok(unknown_hierarchy_write());};
    if scopes.is_empty() || scopes.len()>64 || scopes.iter().any(|scope|scope.as_str().is_none_or(|scope| !valid_scope(scope))) {return Ok(unknown_hierarchy_write());}
    let mut request=ApiRequest::get("user");request.max_bytes=64*1024;
    let response=match client.request(request,cancel).await {
        Ok(response)=>response,
        Err(ForgeError::PermissionDenied(_)|ForgeError::NotFound(_)|ForgeError::Unsupported(_))=>return Ok(unknown_hierarchy_write()),
        Err(error)=>return Err(error),
    };
    if response.status!=200 || response.truncation.is_some() {return Ok(unknown_hierarchy_write());}
    let user:Value=match response.json() {Ok(user)=>user,Err(_)=>return Ok(unknown_hierarchy_write())};
    if user["id"].as_u64()!=token["user_id"].as_u64() {return Ok(unknown_hierarchy_write());}
    Ok(if scopes.iter().any(|scope|scope.as_str()==Some("api")) {ForgeAccountPermission::Allowed} else {denied()})
}

fn github_hierarchy_denied()->ForgeAccountPermission {
    ForgeAccountPermission::Denied {reason:"This account or token cannot add child issues in this repository.".into()}
}

fn github_hierarchy_role(value:&Value)->ForgeAccountPermission {
    if value["archived"].as_bool()==Some(true) {return github_hierarchy_denied();}
    if value["archived"].as_bool()!=Some(false) {return unknown_hierarchy_write();}
    let Some(permissions)=value["permissions"].as_object() else {return unknown_hierarchy_write();};
    // Triage is optional in repository schemas. Explicit Write, Maintain and
    // Admin roles are higher standard roles, not a substitute token grant.
    // https://docs.github.com/en/organizations/managing-user-access-to-your-organizations-repositories/managing-repository-roles/repository-roles-for-an-organization
    let keys=["triage","push","maintain","admin"];
    if keys.iter().any(|key|permissions.get(*key).is_some_and(|value| !value.is_boolean())) {return unknown_hierarchy_write();}
    if keys.iter().any(|key|permissions.get(*key).and_then(Value::as_bool)==Some(true)) {return ForgeAccountPermission::Allowed;}
    if ["triage","push","admin"].iter().all(|key|permissions.get(*key).and_then(Value::as_bool)==Some(false)) {return github_hierarchy_denied();}
    unknown_hierarchy_write()
}

// GitHub requires triage-or-higher AND a token authorized for repository writes.
// Role, readable children, requested scopes and X-Accepted-* headers are not grants.
// https://github.com/github/docs/blob/main/content/issues/tracking-your-work-with-issues/using-issues/adding-sub-issues.md
// https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/scopes-for-oauth-apps
fn github_hierarchy_repository_permission(value:&Value,headers:&reqwest::header::HeaderMap)->ForgeAccountPermission {
    let denied=github_hierarchy_denied;
    let role=github_hierarchy_role(value);
    if !matches!(role,ForgeAccountPermission::Allowed) {return role;}
    let mut scopes=headers.get_all("x-oauth-scopes").iter();
    let Some(header)=scopes.next() else {return unknown_hierarchy_write();};
    if scopes.next().is_some() {return unknown_hierarchy_write();}
    let Ok(scopes)=header.to_str() else {return unknown_hierarchy_write();};
    let scopes=scopes.trim();
    if !scopes.is_empty() && scopes.split(',').any(|scope|scope.trim().is_empty() || !scope.trim().bytes().all(|byte|byte.is_ascii_alphanumeric() || matches!(byte,b':'|b'_'|b'-'))) {return unknown_hierarchy_write();}
    if scopes.split(',').any(|scope|scope.trim()=="repo") {return ForgeAccountPermission::Allowed;}
    if scopes.split(',').any(|scope|scope.trim()=="public_repo") {
        return match (value["private"].as_bool(),value["visibility"].as_str()) {
            (Some(false),Some("public"))=>ForgeAccountPermission::Allowed,
            (Some(true),_)=>denied(),
            _=>unknown_hierarchy_write(),
        };
    }
    denied()
}

/// Fresh observations only. Native admission requires `repository_access`, while
/// hierarchy preparation additionally requires `hierarchy_write` and exact parent proof.
/// Never persist these permissions or use installation-time metadata as a grant.
pub struct GithubInstallationPermission {
    pub repository_access: ForgeAccountPermission,
    pub hierarchy_write: ForgeAccountPermission,
}

impl GithubInstallationPermission {
    fn unknown()->Self {Self {repository_access:unknown_hierarchy_write(),hierarchy_write:unknown_hierarchy_write()}}
}

/// Uses the current App user credential and enrolled installation IDs. The API
/// lists installations of the authenticating App, not arbitrary readable Apps.
/// https://docs.github.com/en/rest/apps/installations#list-app-installations-accessible-to-the-user-access-token
/// At most 100 pages per endpoint, 100 entries and 1 MiB per page. The total
/// request bound is 100 times one plus the captured enrolled-installation count.
/// Call only for native repository admission or hierarchy eligibility, never as
/// additional discovery for ordinary issue reads or watcher polling.
pub async fn github_installation_permission(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,cancel:&CancellationToken)->Result<GithubInstallationPermission,ForgeError> {
    if cancel.is_cancelled() {return Err(ForgeError::Cancelled("GitHub installation lookup cancelled.".into()));}
    let origin=client.origin();
    if origin.provider!=ForgeKind::Github || context.repository.origin!=origin.id
        || context.origin_revision!=origin.revision || context.ca_policy!=origin.ca_policy {
        return Err(invalid("GitHub installation deployment context changed."));
    }
    let Some(NativeAccountEvidence::Verified(account))=client.native_account_evidence(context)? else {return Ok(GithubInstallationPermission::unknown());};
    if account.id!=context.account || account.origin!=origin.id || account.authorization_generation!=context.authorization_generation
        || account.state!=ForgeAccountState::Ready {return Err(ForgeError::Conflict("GitHub installation account authority changed.".into()));}
    if account.method!=ForgeAuthMethod::GithubApp || account.installations.is_empty() || account.installations.len()>10_000 {
        return Ok(GithubInstallationPermission::unknown());
    }
    let result=github_installation_permission_inner(client,context,account,cancel).await;
    if cancel.is_cancelled() {return Err(ForgeError::Cancelled("GitHub installation lookup cancelled.".into()));}
    match client.native_account_evidence(context)? {
        Some(NativeAccountEvidence::Verified(current)) if current==account=>{},
        _=>return Ok(GithubInstallationPermission::unknown()),
    }
    match result {
        // Unavailable or malformed operation proof must not hide readable children.
        Err(ForgeError::PermissionDenied(_)|ForgeError::NotFound(_)|ForgeError::Unsupported(_)|ForgeError::Failed(_)|ForgeError::RateLimited { .. })=>Ok(GithubInstallationPermission::unknown()),
        result=>result,
    }
}

async fn github_installation_permission_inner(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,account:&NativeForgeAccount,cancel:&CancellationToken)->Result<GithubInstallationPermission,ForgeError> {
    let StableRepositoryId::Github {repository_id,node_id}=&context.repository.id else {return Err(invalid("GitHub installation requires a GitHub repository."));};
    let mut remaining=account.installations.len().checked_add(1).and_then(|count|count.checked_mul(100))
        .ok_or_else(||invalid("GitHub installation request bound overflowed."))?;
    let enrolled:std::collections::BTreeSet<&str>=account.installations.iter().map(String::as_str).collect();
    let mut candidates=Vec::new();
    let mut seen=std::collections::BTreeSet::new();
    let mut app_id=None;
    let mut client_id:Option<String>=None;
    let mut page=1;
    loop {
        remaining-=1;
        let result=crate::transport::request_rest_page_with_limits::<Value>(client,ApiRequest::get("user/installations"),"/installations",page,100,100,cancel).await?;
        if result.truncated {return Ok(GithubInstallationPermission::unknown());}
        for installation in result.items {
            let installation_id=id(&installation,"id")?;
            if !seen.insert(installation_id.clone()) {return Ok(GithubInstallationPermission::unknown());}
            let Some(current_app)=installation["app_id"].as_u64().filter(|id|*id>0) else {return Ok(GithubInstallationPermission::unknown());};
            if app_id.is_some_and(|expected|expected!=current_app) {return Ok(GithubInstallationPermission::unknown());}
            app_id=Some(current_app);
            if let Some(value)=installation.get("client_id") {
                let Some(value)=value.as_str().filter(|value| !value.is_empty() && value.len()<=128 && value.bytes().all(|byte|byte.is_ascii_alphanumeric() || matches!(byte,b'_'|b'-'|b'.'))) else {return Ok(GithubInstallationPermission::unknown());};
                if client_id.as_deref().is_some_and(|expected|expected!=value) {return Ok(GithubInstallationPermission::unknown());}
                if client_id.is_none() {client_id=Some(value.into());}
            }
            if !enrolled.contains(installation_id.as_str()) {continue;}
            match (installation.get("suspended_at"),installation.get("suspended_by")) {
                (Some(Value::Null),Some(Value::Null))=>{},
                (Some(Value::String(_)),Some(Value::Object(_)))=>continue,
                _=>return Ok(GithubInstallationPermission::unknown()),
            }
            if !matches!(installation["repository_selection"].as_str(),Some("all"|"selected")) {return Ok(GithubInstallationPermission::unknown());}
            let permission=match installation.get("permissions").and_then(Value::as_object) {
                Some(permissions)=>match permissions.get("issues") {
                    Some(Value::String(value)) if value=="write"=>Some(true),
                    Some(Value::String(value)) if value=="read"=>Some(false),
                    None=>Some(false),
                    _=>None,
                },
                None=>None,
            };
            candidates.push((installation_id,permission));
        }
        match result.next_page {Some(next)=>page=next,None=>break}
    }
    for (installation,grant) in candidates {
        let path=format!("user/installations/{installation}/repositories");
        let mut page=1;
        loop {
            if remaining==0 {return Ok(GithubInstallationPermission::unknown());}
            remaining-=1;
            let result=crate::transport::request_rest_page_with_limits::<Value>(client,ApiRequest::get(&path),"/repositories",page,100,100,cancel).await?;
            if result.truncated {return Ok(GithubInstallationPermission::unknown());}
            for repository in result.items {
                if id(&repository,"id")?!=*repository_id {continue;}
                if repository["node_id"].as_str()!=Some(node_id.as_str()) {return Ok(GithubInstallationPermission::unknown());}
                let hierarchy_write=match grant {Some(true)=>github_hierarchy_role(&repository),Some(false)=>github_hierarchy_denied(),None=>unknown_hierarchy_write()};
                return Ok(GithubInstallationPermission {repository_access:ForgeAccountPermission::Allowed,hierarchy_write});
            }
            match result.next_page {Some(next)=>page=next,None=>break}
        }
    }
    Ok(GithubInstallationPermission {repository_access:ForgeAccountPermission::Denied {reason:"The selected repository is not in a current accessible GitHub App installation.".into()},hierarchy_write:github_hierarchy_denied()})
}

async fn github_hierarchy_write_permission(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,repository:&Repository,handle:&ForgeResourceHandle,number:&str,cancel:&CancellationToken)->Result<ForgeAccountPermission,ForgeError> {
    let permission=match client.native_account_evidence(context)? {
        Some(NativeAccountEvidence::Unknown)=>unknown_hierarchy_write(),
        Some(NativeAccountEvidence::Verified(account)) if account.method==ForgeAuthMethod::GithubApp=>{
            if !matches!(repository.hierarchy_role,ForgeAccountPermission::Allowed) {return Ok(repository.hierarchy_role.clone());}
            github_installation_permission(client,context,cancel).await?.hierarchy_write
        },
        _=>repository.hierarchy_write.clone(),
    };
    if !matches!(permission,ForgeAccountPermission::Allowed) {return Ok(permission);}
    if !matches!(&handle.resource,ForgeResourceId::Github {node_id:Some(_),number:Some(_),..}) {return Ok(unknown_hierarchy_write());}
    // Bind the repository/token grant to the exact parent, not just a reusable issue number.
    let mut request=ApiRequest::get(format!("{}/issues/{number}",repository.api));request.max_bytes=1024*1024;
    let response=client.request(request,cancel).await;
    // Optional write evidence may be unavailable, but authority loss is not a
    // read-only fallback. Check it before publishing already-readable children.
    if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Hierarchy permission lookup cancelled.".into()));}
    let current=client.native_account_evidence(context)?;
    validate_handle(client.origin(),context,handle)?;
    let response=match response {
        Ok(value)=>value,
        Err(ForgeError::PermissionDenied(_))=>return Ok(ForgeAccountPermission::Denied {reason:"This account cannot access the selected parent issue.".into()}),
        Err(ForgeError::NotFound(_) | ForgeError::Unsupported(_) | ForgeError::Failed(_) | ForgeError::RateLimited { .. })=>return Ok(unknown_hierarchy_write()),
        Err(error)=>return Err(error),
    };
    if matches!(current,Some(NativeAccountEvidence::Unknown)) || response.status!=200 || response.truncation.is_some() {return Ok(unknown_hierarchy_write());}
    let value=match response.json() {Ok(value)=>value,Err(_)=>return Ok(unknown_hierarchy_write())};
    let observed=match issue(client,context,repository,&value) {
        Ok(observed)=>observed,
        // These errors describe malformed or foreign provider observations, not
        // a change to the admitted account/context checked above.
        Err(ForgeError::Failed(_) | ForgeError::Input(_))=>return Ok(unknown_hierarchy_write()),
        Err(error)=>return Err(error),
    };
    if !observed.handle.same_resource(handle) || observed.handle.resource!=handle.resource {return Err(invalid("Hierarchy permission belongs to another parent issue."));}
    // Borrow again after provider I/O so a changed native context cannot publish.
    if matches!(client.native_account_evidence(context)?,Some(NativeAccountEvidence::Unknown)) {return Ok(unknown_hierarchy_write());}
    Ok(ForgeAccountPermission::Allowed)
}

fn unavailable(error:ForgeError)->Result<ForgeIssueRelations,ForgeError> {
    let (support,permission)=match error {
        ForgeError::Unsupported(reason)=>(ForgeFeatureSupport::Unsupported {reason},ForgeAccountPermission::Unknown {reason:"Not available on this deployment.".into()}),
        ForgeError::NotFound(reason)=>(ForgeFeatureSupport::Unknown {reason},ForgeAccountPermission::Unknown {reason:"Endpoint availability is not confirmed.".into()}),
        ForgeError::PermissionDenied(reason)=>(ForgeFeatureSupport::Unknown {reason:"Feature availability is not confirmed for this account.".into()},ForgeAccountPermission::Denied {reason}),
        error=>return Err(error),
    };
    Ok(ForgeIssueRelations {support,permission,write_permission:unknown_hierarchy_write(),page:ForgeIssuePage {items:vec![],next_page:None,truncated:false}})
}
async fn relations(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,repository:&Repository,handle:&ForgeResourceHandle,kind:ForgeIssueRelationKind,ordinal:u32,cancel:&CancellationToken)->Result<ForgeIssueRelations,ForgeError> {
    let number=number(client,context,handle)?;
    let github=client.origin().provider==ForgeKind::Github;
    if !github && kind==ForgeIssueRelationKind::Children {return children(client,context,repository,handle,number,ordinal,cancel).await;}
    if !github && matches!(kind,ForgeIssueRelationKind::Related|ForgeIssueRelationKind::Blocking|ForgeIssueRelationKind::BlockedBy) {
        return gitlab_links(client,context,repository,number,kind,ordinal,cancel).await;
    }
    let endpoint=match (github,kind) {
        (true,ForgeIssueRelationKind::Children)=>"sub_issues",
        (true,ForgeIssueRelationKind::BlockedBy)=>"dependencies/blocked_by",
        (true,ForgeIssueRelationKind::Blocking)=>"dependencies/blocking",
        (false,ForgeIssueRelationKind::Reviews)=>"related_merge_requests",
        _=>return unavailable(ForgeError::Unsupported("This relation has no native endpoint.".into())),
    };
    let result=match request_rest_page::<Value>(client,ApiRequest::get(format!("{}/issues/{number}/{endpoint}",repository.api)),"",ordinal,FORGE_ISSUE_PAGE_SIZE,cancel).await {Ok(value)=>value,Err(error)=>return unavailable(error)};
    let mut items=Vec::with_capacity(result.items.len());
    for value in result.items {
        let target=linked_handle(client,context,repository,&value,kind==ForgeIssueRelationKind::Reviews,cancel).await?;
        items.push(ForgeIssueRelation {kind,target,title:text(&value,"title")?.into()});
    }
    let write_permission=if github && kind==ForgeIssueRelationKind::Children {github_hierarchy_write_permission(client,context,repository,handle,number,cancel).await?} else {unknown_hierarchy_write()};
    Ok(ForgeIssueRelations {support:ForgeFeatureSupport::Supported,permission:ForgeAccountPermission::Allowed,write_permission,page:ForgeIssuePage {items,next_page:result.next_page,truncated:result.truncated}})
}

async fn gitlab_links(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,repository:&Repository,number:&str,kind:ForgeIssueRelationKind,ordinal:u32,cancel:&CancellationToken)->Result<ForgeIssueRelations,ForgeError> {
    if !(1..=FORGE_ISSUE_MAX_PAGES).contains(&ordinal) {return Err(invalid("Issue relation page exceeds its bound."));}
    // GitLab returns all visible links. These are presentation pages, not invented provider continuations.
    let mut request=ApiRequest::get(format!("{}/issues/{number}/links",repository.api));request.max_bytes=1024*1024;
    let response=match client.request(request,cancel).await {Ok(value)=>value,Err(error)=>return unavailable(error)};
    if response.status!=200 || response.truncation.is_some() {return Err(malformed("Issue links require a complete bounded response."));}
    let values:Vec<Value>=response.json()?;
    let start=(ordinal as usize-1)*FORGE_ISSUE_PAGE_SIZE as usize;
    let mut matching=0usize;let mut blocking_observed=false;let mut items=Vec::new();
    let origin=url::Url::parse(&client.origin().web_base).map_err(|_|invalid("Invalid forge web origin."))?;
    for value in values {
        let actual=match value["link_type"].as_str() {Some("blocks")=>ForgeIssueRelationKind::Blocking,Some("is_blocked_by")=>ForgeIssueRelationKind::BlockedBy,Some("relates_to")=>ForgeIssueRelationKind::Related,_=>return Err(malformed("Unknown native issue relation."))};
        blocking_observed|=matches!(actual,ForgeIssueRelationKind::Blocking|ForgeIssueRelationKind::BlockedBy);
        // Validate every native row, including rows outside the selected presentation page.
        if !["id","iid","project_id"].iter().all(|key| value.get(*key).is_some_and(valid_id)) {return Err(malformed("Invalid native issue link identity."));}
        text(&value,"title")?;
        let destination=url::Url::parse(text(&value,"web_url")?).map_err(|_|malformed("Invalid relation destination."))?;
        if destination.origin()!=origin.origin() || !destination.username().is_empty() || destination.password().is_some() {return Err(invalid("Issue link leaves the native deployment."));}
        if actual!=kind {continue;}
        if matching>=start && items.len()<FORGE_ISSUE_PAGE_SIZE as usize {
            let target=linked_handle(client,context,repository,&value,false,cancel).await?;
            items.push(ForgeIssueRelation {kind,target,title:text(&value,"title")?.into()});
        }
        matching+=1;
    }
    let support=if kind!=ForgeIssueRelationKind::Related && !blocking_observed {ForgeFeatureSupport::Unknown {reason:"No native blocking relation was observed.".into()}} else {ForgeFeatureSupport::Supported};
    let has_next=matching>start+FORGE_ISSUE_PAGE_SIZE as usize;
    Ok(ForgeIssueRelations {support,permission:ForgeAccountPermission::Allowed,write_permission:unknown_hierarchy_write(),page:ForgeIssuePage {items,next_page:(has_next && ordinal<FORGE_ISSUE_MAX_PAGES).then_some(ordinal+1),truncated:matching>(FORGE_ISSUE_MAX_PAGES*FORGE_ISSUE_PAGE_SIZE) as usize}})
}

async fn children(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,repository:&Repository,handle:&ForgeResourceHandle,number:&str,ordinal:u32,cancel:&CancellationToken)->Result<ForgeIssueRelations,ForgeError> {
    if !(1..=FORGE_ISSUE_MAX_PAGES).contains(&ordinal) {return Err(invalid("Child work item page exceeds its bound."));}
    let ForgeResourceId::Gitlab {id:parent_id,..}=&handle.resource else {return Err(invalid("Select a GitLab parent work item."));};
    let expected_parent=format!("gid://gitlab/WorkItem/{parent_id}");
    const WITH_PERMISSION:&str="query NoliIssueChildren($path: ID!, $iid: String!, $cursor: String) { namespace(fullPath:$path) { workItem(iid:$iid) { id iid namespace { fullPath } userPermissions { adminParentLink } widgets { __typename ... on WorkItemWidgetHierarchy { children(first:50, after:$cursor) { nodes { id iid title webUrl namespace { fullPath } } pageInfo { hasNextPage endCursor } } } } } } }";
    const READ_ONLY:&str="query NoliIssueChildren($path: ID!, $iid: String!, $cursor: String) { namespace(fullPath:$path) { workItem(iid:$iid) { id iid namespace { fullPath } widgets { __typename ... on WorkItemWidgetHierarchy { children(first:50, after:$cursor) { nodes { id iid title webUrl namespace { fullPath } } pageInfo { hasNextPage endCursor } } } } } } }";
    let mut with_permission=true;
    let mut cursor=Value::Null;
    let mut seen=std::collections::HashSet::new();
    let mut page=1;
    let (nodes,has_next,write_permission)=loop {
        let mut request=ApiRequest::graphql_query(if with_permission {WITH_PERMISSION} else {READ_ONLY},serde_json::json!({"path":repository.native.path,"iid":number,"cursor":cursor}),1)?;
        request.max_bytes=1024*1024;
        let response=match client.request(request,cancel).await {
            Ok(value)=>value,
            // Only transport::http::graphql_errors' known undefinedField/undefinedType
            // classification permits one read-only retry. Permission/tier/complexity
            // failures do not retry or become write evidence.
            Err(ForgeError::Unsupported(reason)) if with_permission && reason=="This deployment does not expose the requested GraphQL schema fields or types."=>{with_permission=false;continue;},
            Err(error)=>return unavailable(error),
        };
        if response.status!=200 || response.truncation.is_some() {return Err(malformed("Child work items require a complete bounded response."));}
        let mut body:Value=response.json()?;
        if body["errors"].as_array().is_some_and(|errors| !errors.is_empty()) {return Err(malformed("Child work item query returned GraphQL errors; partial data is not accepted."));}
        let work=&mut body["data"]["namespace"]["workItem"];
        if work.is_null() {return unavailable(ForgeError::NotFound("Work item is not visible to this account.".into()));}
        if work["id"].as_str()!=Some(expected_parent.as_str())
            || work["iid"].as_str()!=Some(number) || work["namespace"]["fullPath"].as_str()!=Some(repository.native.path.as_str()) {
            return Err(invalid("Child work item response belongs to another parent or repository."));
        }
        let ability=work["userPermissions"]["adminParentLink"].as_bool();
        let widget=work["widgets"].as_array_mut().and_then(|items| items.iter_mut().find(|v|v["__typename"].as_str()==Some("WorkItemWidgetHierarchy")));
        let Some(widget)=widget else {return unavailable(ForgeError::Unsupported("This work item has no hierarchy widget.".into()));};
        let has_next=widget["children"]["pageInfo"]["hasNextPage"].as_bool().ok_or_else(||malformed("Missing child connection page info."))?;
        let next=widget["children"]["pageInfo"]["endCursor"].as_str();
        if has_next && next.is_none_or(|value|value.is_empty() || value.len()>16*1024) {return Err(malformed("Invalid child connection cursor."));}
        let nodes=widget["children"]["nodes"].as_array().ok_or_else(||malformed("Missing child work item connection."))?;
        if nodes.len()>FORGE_ISSUE_PAGE_SIZE as usize {return Err(malformed("Child work item connection exceeds its bound."));}
        if has_next && seen.contains(next.unwrap_or_default()) {return Err(malformed("Child work item pagination repeated a cursor."));}
        if page==ordinal {
            let write_permission=if with_permission {hierarchy_write_permission(client,context,ability,cancel).await?} else {unknown_hierarchy_write()};
            let Value::Array(nodes)=widget["children"]["nodes"].take() else {return Err(malformed("Missing child work item connection."));};
            break (nodes,has_next,write_permission);
        }
        if !has_next {return Err(invalid("Child work item page no longer exists."));}
        let next=next.ok_or_else(||malformed("Missing child connection cursor."))?;
        seen.insert(next.to_owned());cursor=next.into();
        page+=1;
    };
    let mut items=Vec::with_capacity(nodes.len());
    for value in nodes {
        let path=text(&value["namespace"],"fullPath")?;
        let native=if path==repository.native.path {repository.native.clone()} else {resolve_repository(client,RepositorySelector::Path(path.into()),cancel).await?.repository};
        let id=text(&value,"id")?.strip_prefix("gid://gitlab/WorkItem/").ok_or_else(||malformed("Invalid work item native ID."))?;
        let target_repository=Repository {native,api:String::new(),hierarchy_write:unknown_hierarchy_write(),hierarchy_role:unknown_hierarchy_write()};
        let destination=web_destination(&target_repository,text(&value,"webUrl")?)?;
        let target=resource_handle(client.origin(),&context.account,&target_repository.native.repository.id,ForgeResourceKind::Issue,ForgeResourceId::Gitlab {id:id.into(),number:Some(text(&value,"iid")?.into())},destination)?;
        items.push(ForgeIssueRelation {kind:ForgeIssueRelationKind::Children,target,title:text(&value,"title")?.into()});
    }
    Ok(ForgeIssueRelations {support:ForgeFeatureSupport::Supported,permission:ForgeAccountPermission::Allowed,write_permission,page:ForgeIssuePage {items,next_page:(has_next && ordinal<FORGE_ISSUE_MAX_PAGES).then_some(ordinal+1),truncated:has_next && ordinal==FORGE_ISSUE_MAX_PAGES}})
}

/// Cache data is typed but remains untrusted until its identities and result variant match.
pub fn validate_data(context:&ForgeCacheContext,read:&ForgeIssueRead,data:&ForgeIssueData)->Result<(),ForgeError> {
    let validate=|handle:&ForgeResourceHandle| handle.validate_for(context).map_err(invalid);
    let related = |handle: &ForgeResourceHandle| {
        if handle.origin != context.repository.origin || handle.repository.provider() != context.repository.id.provider() {
            return Err(invalid("Related issue resource belongs to another deployment."));
        }
        let mut target = context.clone();
        target.repository.id = handle.repository.clone();
        handle.validate_for(&target).map_err(invalid)
    };
    let bounded = |len: usize, next: Option<u32>, ordinal: u32| {
        if len > FORGE_ISSUE_PAGE_SIZE as usize || !(1..=FORGE_ISSUE_MAX_PAGES).contains(&ordinal)
            || next.is_some_and(|next| next != ordinal + 1 || next > FORGE_ISSUE_MAX_PAGES) {
            Err(invalid("Cached issue pagination exceeds its request boundary."))
        } else { Ok(()) }
    };
    let milestone = |value: Option<&ForgeIssueMilestone>| if value.is_none_or(valid_milestone) { Ok(()) } else { Err(invalid("Cached milestone is invalid.")) };
    match (read,data) {
        (ForgeIssueRead::Incidents {read},ForgeIssueData::Incidents(data)) => {
            if context.repository.id.provider() != ForgeKind::Gitlab {return Err(invalid("Incident cache belongs to another provider."));}
            let check = |value:&ForgeIssue| -> Result<(),ForgeError> {validate(&value.handle)?; if value.handle.kind != ForgeResourceKind::Issue || value.issue_type.as_deref() != Some("incident") {return Err(invalid("Cached resource is not an incident."));} Ok(())};
            match (read,data) {
                (ForgeIncidentRead::List {page:ordinal,..},ForgeIncidentData::List(page)) => {bounded(page.items.len(),page.next_page,*ordinal)?;for item in &page.items {check(item)?;}},
                (ForgeIncidentRead::Detail {handle},ForgeIncidentData::Detail(value)) if value.handle.same_resource(handle) => check(value)?,
                _ => return Err(invalid("Cached incident result differs from its request.")),
            }
        },
        (ForgeIssueRead::GitlabFields {handle},ForgeIssueData::GitlabFields(value)) => {validate(&value.handle)?;if context.repository.id.provider() != ForgeKind::Gitlab || !value.handle.same_resource(handle) || value.handle.kind != ForgeResourceKind::Issue {return Err(invalid("Cached GitLab issue field identity differs."));}},
        (ForgeIssueRead::List {page:ordinal,..},ForgeIssueData::List(page))=>{
            bounded(page.items.len(),page.next_page,*ordinal)?;
            for value in &page.items {validate(&value.handle)?;milestone(value.milestone.as_ref())?; if value.handle.kind != ForgeResourceKind::Issue {return Err(invalid("Issue list contains another resource kind."));}}
        },
        (ForgeIssueRead::Detail {handle},ForgeIssueData::Detail(value))=>{validate(&value.handle)?;milestone(value.milestone.as_ref())?;if !value.handle.same_resource(handle){return Err(invalid("Cached issue identity changed."));}},
        (ForgeIssueRead::Lifecycle {handle},ForgeIssueData::Lifecycle(value))=>{validate(&value.handle)?;if !value.handle.same_resource(handle){return Err(invalid("Cached lifecycle identity changed."));}},
        (ForgeIssueRead::GithubMetadata {handle},ForgeIssueData::GithubMetadata(value))=>{validate(&value.handle)?;if !value.handle.same_resource(handle) || value.available_types.len()>2000 {return Err(invalid("Cached GitHub issue metadata changed."));}},
        (ForgeIssueRead::Timeline {page:ordinal,..},ForgeIssueData::Timeline(page))=>{
            bounded(page.items.len(),page.next_page,*ordinal)?;
            for value in &page.items {
                if let Some(handle)=&value.resource {related(handle)?;}
                if let Some(commit)=&value.commit {
                    if commit.repository!=context.repository || !(commit.sha.len()==40 || commit.sha.len()==64) || !commit.sha.bytes().all(|b| b.is_ascii_hexdigit()) {return Err(invalid("Cached linked commit identity is invalid."));}
                    let destination = url::Url::parse(&commit.web_url).map_err(|_| invalid("Invalid cached commit destination."))?;
                    let origin = url::Url::parse(&context.repository.origin.0).map_err(|_| invalid("Invalid cached commit origin."))?;
                    if destination.origin()!=origin.origin() || !destination.username().is_empty() || destination.password().is_some() {return Err(invalid("Cached commit destination leaves its origin."));}
                }
            }
        },
        (ForgeIssueRead::Metadata {page:ordinal,..},ForgeIssueData::Metadata(page))=>{bounded(page.items.len(),page.next_page,*ordinal)?;},
        (ForgeIssueRead::Milestones {page:ordinal,..},ForgeIssueData::Milestones(page))=>{
            bounded(page.items.len(),page.next_page,*ordinal)?;
            let mut seen=std::collections::HashSet::with_capacity(page.items.len());
            for item in &page.items {
                milestone(Some(&item.milestone))?;
                // Rows are keyed by native milestone ID.
                if !seen.insert(item.milestone.id.as_str()) {return Err(invalid("Cached milestone page repeats a milestone."));}
                if item.progress.is_some_and(|progress| progress.closed > progress.total) {return Err(invalid("Cached milestone progress is invalid."));}
            }
        },
        (ForgeIssueRead::Relations {kind,page:ordinal,..},ForgeIssueData::Relations(value))=>{
            bounded(value.page.items.len(),value.page.next_page,*ordinal)?;
            for item in &value.page.items {related(&item.target)?;if item.kind != *kind {return Err(invalid("Cached relation kind changed."));}}
        },
        _=>return Err(invalid("Cached issue response does not match the read intent.")),
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use parking_lot::Mutex;
    use crate::transport::{ApiResponse, Validators};

    struct Fixture { origin: ForgeOrigin, responses: Mutex<VecDeque<Result<ApiResponse,ForgeError>>>, requests: Mutex<Vec<Vec<(String,String)>>>, paths: Mutex<Vec<String>>, graphql: Mutex<Vec<Value>>, grant: Option<noli_ui_api::NativeForgeAccount>, authority: Option<ForgeCacheContext>, bare: bool }
    impl ForgeRequester for Fixture {
        fn origin(&self)->&ForgeOrigin {&self.origin}
        fn native_account_evidence(&self, context:&ForgeCacheContext)->Result<Option<NativeAccountEvidence<'_>>,ForgeError> {
            if self.bare || (self.origin.provider!=ForgeKind::Gitlab && self.grant.is_none()) {return Ok(None);}
            if self.authority.as_ref().is_some_and(|authority|authority!=context) || self.grant.as_ref().is_some_and(|account|account.id!=context.account || account.origin!=context.repository.origin || account.authorization_generation!=context.authorization_generation) {
                return Err(ForgeError::Conflict("Fixture account authority changed.".into()));
            }
            Ok(Some(match &self.grant {Some(account)=>NativeAccountEvidence::Verified(account),None=>NativeAccountEvidence::Unknown}))
        }
        async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse,ForgeError> {
            if cancel.is_cancelled() {return Err(ForgeError::Cancelled("fixture cancelled".into()));}
            assert!(!request.is_mutation(),"Hierarchy eligibility must never use a mutation probe.");
            if let Some(key)=request.rest_read_cache_key() {let key:Value=serde_json::from_str(&key).unwrap();self.paths.lock().push(key[0].as_str().unwrap().into());}
            if request.is_graphql_read() {self.graphql.lock().push(serde_json::from_slice(request.body().unwrap()).unwrap());}
            self.requests.lock().push(request.query);
            self.responses.lock().pop_front().expect("unexpected native request")
        }
    }
    impl Fixture {
        fn set_verified_scopes(&mut self, context:&ForgeCacheContext, scopes:&[&str]) {
            self.authority=Some(context.clone());
            self.grant=Some(noli_ui_api::NativeForgeAccount {
                id:context.account.clone(),origin:context.repository.origin.clone(),user_id:"7".into(),login:"actor".into(),
                method:noli_ui_api::ForgeAuthMethod::ScopedToken,scopes:scopes.iter().map(|scope|(*scope).into()).collect(),
                installations:Vec::new(),installation_access:Vec::new(),app_install_url:None,verified_ms:1,scope:noli_ui_api::ForgeCredentialScope::ThisMachine,
                state:noli_ui_api::ForgeAccountState::Ready,source_machine:None,authorization_generation:context.authorization_generation,
            });
        }
        fn set_github_app(&mut self,context:&ForgeCacheContext) {
            self.set_verified_scopes(context,&[]);
            let account=self.grant.as_mut().unwrap();
            account.method=ForgeAuthMethod::GithubApp;
            account.installations=vec!["42".into()];
            // Optimistic old metadata must not substitute fresh proof.
            account.installation_access=vec![ForgeGithubInstallationAccess {installation_id:"42".into(),app_slug:Some("fixture-app".into()),configure_url:None,repository_selection:Some("all".into()),permissions:std::collections::BTreeMap::from([("issues".into(),"write".into())])}];
        }
    }
    fn response(body:Value,link:Option<&str>)->Result<ApiResponse,ForgeError> {
        let mut headers=reqwest::header::HeaderMap::new();
        if let Some(link)=link {headers.insert("link",link.parse().unwrap());}
        Ok(ApiResponse {status:200,headers,body:crate::transport::ApiBody::Bytes(serde_json::to_vec(&body).unwrap()),validators:Validators::default(),truncation:None})
    }
    fn fixture(provider:ForgeKind,responses:Vec<Result<ApiResponse,ForgeError>>)->(Fixture,ForgeCacheContext) {
        let origin=crate::origins::default_origin(provider,"https://forge.fixture.invalid").unwrap();
        let repository=match provider {ForgeKind::Github=>StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()},ForgeKind::Gitlab=>StableRepositoryId::Gitlab {project_id:"17".into()}};
        let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:repository},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
        (Fixture {origin,responses:Mutex::new(responses.into()),requests:Mutex::new(Vec::new()),paths:Mutex::new(Vec::new()),graphql:Mutex::new(Vec::new()),grant:None,authority:None,bare:false},context)
    }
    fn repository_body(provider:ForgeKind)->Value {
        match provider {ForgeKind::Github=>serde_json::json!({"id":17,"node_id":"R_17","full_name":"team/repo-name","html_url":"https://forge.fixture.invalid/team/repo-name"}),ForgeKind::Gitlab=>serde_json::json!({"id":17,"path_with_namespace":"team/repo-name","web_url":"https://forge.fixture.invalid/team/repo-name"})}
    }
    fn issue_body(provider:ForgeKind)->Value {
        let mut value=serde_json::json!({"id":91,"title":"Native issue","state":"opened","created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z","labels":[],"assignees":[],"milestone":null});
        match provider {
            ForgeKind::Github=>{value["node_id"]="I_91".into();value["number"]=7.into();value["state"]="open".into();value["html_url"]="https://forge.fixture.invalid/team/repo-name/issues/7".into();value["repository_url"]="https://forge.fixture.invalid/api/v3/repos/team/repo-name".into();value["body"]="**untrusted**".into();},
            ForgeKind::Gitlab=>{value["project_id"]=17.into();value["iid"]=7.into();value["web_url"]="https://forge.fixture.invalid/team/repo-name/-/issues/7".into();value["description"]="**untrusted**".into();},
        };value
    }
    fn query(provider:ForgeKind)->ForgeIssueQuery {
        match provider {ForgeKind::Github=>ForgeIssueQuery::Github {qualifiers:"is:open label:bug".into()},ForgeKind::Gitlab=>ForgeIssueQuery::Gitlab {search:"native".into(),state:"opened".into(),labels:vec!["bug".into()],milestone:Some("1.0".into()),assignee_id:Some("9".into()),author_id:None,confidential:Some(false),order_by:"updated_at".into(),sort:"desc".into()}}
    }
    #[tokio::test]
    async fn native_github_and_self_hosted_gitlab_browse_and_detail_keep_real_identity() {
        for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
            let item=issue_body(provider);
            let list=if provider==ForgeKind::Github {serde_json::json!({"items":[item.clone()],"total_count":1,"incomplete_results":false})} else {serde_json::json!([item.clone()])};
            let (client,context)=fixture(provider,vec![response(repository_body(provider),None),response(list,None),response(repository_body(provider),None),response(item,None)]);
            let intent=ForgeIssueRead::List {query:query(provider),page:1};
            let ForgeIssueData::List(list)=read(&client,&context,&intent,&CancellationToken::new()).await.unwrap() else {panic!("list")};
            assert_eq!(list.items.len(),1);assert_eq!(list.items[0].body.as_deref(),Some("**untrusted**"));assert!(list.next_page.is_none());
            let handle=list.items[0].handle.clone();
            let ForgeIssueData::Detail(detail)=read(&client,&context,&ForgeIssueRead::Detail {handle:handle.clone()},&CancellationToken::new()).await.unwrap() else {panic!("detail")};
            assert!(detail.handle.same_resource(&handle));
            let requests=client.requests.lock();
            assert!(requests[1].contains(&("per_page".into(),"50".into())));
            if provider==ForgeKind::Github {
                assert!(requests[1].iter().any(|(key,value)|key=="q"&&value.contains("repo:team/repo-name")&&value.contains("label:bug")));
                assert!(requests[1].contains(&("advanced_search".into(),"true".into())),"grouped qualifiers need GitHub advanced search");
            }
            else {assert!(requests[1].contains(&("assignee_id".into(),"9".into())));assert!(requests[1].contains(&("milestone".into(),"1.0".into())));}
        }
    }
    #[tokio::test]
    async fn native_github_and_gitlab_list_milestones_map_without_per_issue_reads() {
        for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
            // Each provider's native list item milestone shape: GitHub numbers and due_on, GitLab iid, active state and due_date.
            let milestone=match provider {
                ForgeKind::Github=>serde_json::json!({"id":9_007_199_254_740_993_u64,"node_id":"MI_5","number":5,"title":"Sprint \"5\"","state":"open","due_on":"2026-11-01T07:00:00Z","open_issues":3,"closed_issues":1}),
                ForgeKind::Gitlab=>serde_json::json!({"id":51,"iid":5,"project_id":17,"title":"Sprint \"5\"","state":"active","due_date":"2026-11-01","start_date":null}),
            };
            let mut planned=issue_body(provider);planned["milestone"]=milestone;
            let mut unplanned=issue_body(provider);unplanned["id"]=92.into();
            match provider {
                ForgeKind::Github=>{unplanned["node_id"]="I_92".into();unplanned["number"]=8.into();unplanned["html_url"]="https://forge.fixture.invalid/team/repo-name/issues/8".into();},
                ForgeKind::Gitlab=>{unplanned["iid"]=8.into();unplanned["web_url"]="https://forge.fixture.invalid/team/repo-name/-/issues/8".into();},
            }
            let list=if provider==ForgeKind::Github {serde_json::json!({"items":[planned,unplanned],"total_count":2,"incomplete_results":false})} else {serde_json::json!([planned,unplanned])};
            let (client,context)=fixture(provider,vec![response(repository_body(provider),None),response(list,None)]);
            let ForgeIssueData::List(page)=read(&client,&context,&ForgeIssueRead::List {query:query(provider),page:1},&CancellationToken::new()).await.unwrap() else {panic!("list")};
            let expected_id=if provider==ForgeKind::Github {"9007199254740993"} else {"51"};
            assert_eq!(page.items[0].milestone,Some(ForgeIssueMilestone {id:expected_id.into(),title:"Sprint \"5\"".into(),state:ForgeMilestoneState::Open,due_date:Some("2026-11-01".into())}),"{provider:?} milestone keeps its native ID, exact title, state and due date");
            assert_eq!(page.items[1].milestone,None);
            assert_eq!(client.requests.lock().len(),2,"{provider:?} milestones come from the list response, not per-issue reads");
        }
        // Closed milestones and milestones without a due date, in each provider's shape.
        for (provider,value,state,due) in [
            (ForgeKind::Github,serde_json::json!({"id":7,"title":"Done","state":"closed","due_on":null}),ForgeMilestoneState::Closed,None),
            (ForgeKind::Github,serde_json::json!({"id":7,"title":"Late","state":"open","due_on":"2026-03-01T08:00:00Z"}),ForgeMilestoneState::Open,Some("2026-03-01")),
            (ForgeKind::Gitlab,serde_json::json!({"id":7,"title":"Done","state":"closed","due_date":"2026-02-28"}),ForgeMilestoneState::Closed,Some("2026-02-28")),
            (ForgeKind::Gitlab,serde_json::json!({"id":7,"title":"Open","state":"active"}),ForgeMilestoneState::Open,None),
        ] {
            assert_eq!(milestone(&value,provider).unwrap(),Some(ForgeIssueMilestone {id:"7".into(),title:value["title"].as_str().unwrap().into(),state,due_date:due.map(str::to_owned)}),"{provider:?} {value}");
        }
        // Missing identity or title, another provider's state vocabulary and malformed dates are malformed, not silently dropped.
        for (provider,broken) in [
            (ForgeKind::Gitlab,serde_json::json!({"title":"No identity","state":"active"})),(ForgeKind::Gitlab,serde_json::json!({"id":51,"state":"active"})),
            (ForgeKind::Gitlab,serde_json::json!({"id":51,"title":"GitHub state","state":"open"})),(ForgeKind::Github,serde_json::json!({"id":51,"title":"GitLab state","state":"active"})),
            (ForgeKind::Gitlab,serde_json::json!({"id":51,"title":"Bad date","state":"active","due_date":"2026-02-30"})),(ForgeKind::Github,serde_json::json!({"id":51,"title":"Bad date","state":"open","due_on":"Nov 1"})),
            (ForgeKind::Github,serde_json::json!({"id":51,"title":"Partial timestamp","state":"open","due_on":"2026-11-01T07:00"})),
        ] {
            assert!(milestone(&broken,provider).is_err(),"{provider:?} {broken}");
            let mut item=issue_body(provider);item["milestone"]=broken;
            let list=if provider==ForgeKind::Github {serde_json::json!({"items":[item],"total_count":1,"incomplete_results":false})} else {serde_json::json!([item])};
            let (client,context)=fixture(provider,vec![response(repository_body(provider),None),response(list,None)]);
            assert!(read(&client,&context,&ForgeIssueRead::List {query:query(provider),page:1},&CancellationToken::new()).await.is_err());
        }
    }
    #[tokio::test]
    async fn native_github_milestone_list_carries_progress_in_one_rest_request_per_page() {
        let body=serde_json::json!([
            {"id":11,"node_id":"MI_11","number":1,"title":"Sprint 12","state":"open","due_on":"2026-11-01T07:00:00Z","open_issues":5,"closed_issues":7},
            {"id":12,"node_id":"MI_12","number":2,"title":"Shipped","state":"closed","due_on":null,"open_issues":0,"closed_issues":0},
        ]);
        let (client,context)=fixture(ForgeKind::Github,vec![response(repository_body(ForgeKind::Github),None),response(body,None)]);
        let ForgeIssueData::Milestones(page)=read(&client,&context,&ForgeIssueRead::Milestones {state:ForgeMilestoneFilter::All,page:1},&CancellationToken::new()).await.unwrap() else {panic!("milestones")};
        assert_eq!(page.items,vec![
            ForgeMilestoneSummary {milestone:ForgeIssueMilestone {id:"11".into(),title:"Sprint 12".into(),state:ForgeMilestoneState::Open,due_date:Some("2026-11-01".into())},progress:Some(ForgeMilestoneProgress {total:12,closed:7})},
            ForgeMilestoneSummary {milestone:ForgeIssueMilestone {id:"12".into(),title:"Shipped".into(),state:ForgeMilestoneState::Closed,due_date:None},progress:Some(ForgeMilestoneProgress {total:0,closed:0})},
        ]);
        assert!(page.next_page.is_none());
        validate_data(&context,&ForgeIssueRead::Milestones {state:ForgeMilestoneFilter::All,page:1},&ForgeIssueData::Milestones(page)).unwrap();
        let requests=client.requests.lock();
        assert_eq!(requests.len(),2,"repository check plus one milestone page; no issue reads");
        for pair in [("state","all"),("sort","due_on"),("direction","asc"),("per_page","50")] {assert!(requests[1].contains(&(pair.0.into(),pair.1.into())),"{pair:?}");}
        assert!(client.paths.lock()[1].ends_with("repos/team/repo-name/milestones"));
        for (state,native) in [(ForgeMilestoneFilter::Open,"open"),(ForgeMilestoneFilter::Closed,"closed")] {
            let (client,context)=fixture(ForgeKind::Github,vec![response(repository_body(ForgeKind::Github),None),response(serde_json::json!([]),None)]);
            read(&client,&context,&ForgeIssueRead::Milestones {state,page:1},&CancellationToken::new()).await.unwrap();
            assert!(client.requests.lock()[1].contains(&("state".into(),native.into())));
        }
        let broken=serde_json::json!([{"id":11,"title":"No counts","state":"open","due_on":null}]);
        let (client,context)=fixture(ForgeKind::Github,vec![response(repository_body(ForgeKind::Github),None),response(broken,None)]);
        assert!(read(&client,&context,&ForgeIssueRead::Milestones {state:ForgeMilestoneFilter::Open,page:1},&CancellationToken::new()).await.is_err());
    }
    #[tokio::test]
    async fn native_gitlab_milestone_list_uses_one_graphql_query_per_page_with_native_stats() {
        let page_body=|nodes:Value,next:Option<&str>| serde_json::json!({"data":{"project":{"fullPath":"team/repo-name","milestones":{"nodes":nodes,"pageInfo":{"hasNextPage":next.is_some(),"endCursor":next}}}}});
        let first=page_body(serde_json::json!([
            {"id":"gid://gitlab/Milestone/51","title":"Sprint 12","state":"active","dueDate":"2026-11-01","stats":{"totalIssuesCount":12,"closedIssuesCount":7}},
            {"id":"gid://gitlab/Milestone/52","title":"Group plan","state":"closed","dueDate":null,"stats":null},
        ]),Some("c1"));
        let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(first.clone(),None)]);
        let ForgeIssueData::Milestones(page)=read(&client,&context,&ForgeIssueRead::Milestones {state:ForgeMilestoneFilter::Open,page:1},&CancellationToken::new()).await.unwrap() else {panic!("milestones")};
        assert_eq!(page.items,vec![
            ForgeMilestoneSummary {milestone:ForgeIssueMilestone {id:"51".into(),title:"Sprint 12".into(),state:ForgeMilestoneState::Open,due_date:Some("2026-11-01".into())},progress:Some(ForgeMilestoneProgress {total:12,closed:7})},
            ForgeMilestoneSummary {milestone:ForgeIssueMilestone {id:"52".into(),title:"Group plan".into(),state:ForgeMilestoneState::Closed,due_date:None},progress:None},
        ]);
        assert_eq!(page.next_page,Some(2));
        assert_eq!(client.requests.lock().len(),2,"repository check plus one GraphQL query; no REST milestone or issue reads");
        // Page N walks N native cursors; GraphQL timestamps keep their own calendar day.
        let second=page_body(serde_json::json!([{"id":"gid://gitlab/Milestone/53","title":"Later","state":"active","dueDate":"2026-12-01T00:00:00+02:00","stats":{"totalIssuesCount":1,"closedIssuesCount":0}}]),None);
        let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(first.clone(),None),response(second,None)]);
        let ForgeIssueData::Milestones(page)=read(&client,&context,&ForgeIssueRead::Milestones {state:ForgeMilestoneFilter::All,page:2},&CancellationToken::new()).await.unwrap() else {panic!("milestones")};
        assert_eq!(page.items[0].milestone.due_date.as_deref(),Some("2026-12-01"));assert!(page.next_page.is_none());
        assert_eq!(client.requests.lock().len(),3);
        // The recorded GraphQL bodies show the native state filter and that `after` advances from none to page 1's endCursor.
        let bodies=client.graphql.lock();
        assert_eq!(bodies.len(),2);
        assert_eq!(bodies.iter().map(|body|(body["variables"]["path"].clone(),body["variables"]["state"].clone(),body["variables"]["cursor"].clone())).collect::<Vec<_>>(),
            vec![(Value::from("team/repo-name"),Value::Null,Value::Null),(Value::from("team/repo-name"),Value::Null,Value::from("c1"))]);
        assert!(bodies[0]["query"].as_str().unwrap().contains("after: $cursor"));
        drop(bodies);
        let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(first.clone(),None)]);
        read(&client,&context,&ForgeIssueRead::Milestones {state:ForgeMilestoneFilter::Closed,page:1},&CancellationToken::new()).await.unwrap();
        assert_eq!(client.graphql.lock()[0]["variables"]["state"],"closed");
        // A requested page that repeats the cursor it was fetched with cannot advertise another page.
        let repeated=page_body(serde_json::json!([]),Some("c1"));
        let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(first.clone(),None),response(repeated,None)]);
        assert!(read(&client,&context,&ForgeIssueRead::Milestones {state:ForgeMilestoneFilter::All,page:2},&CancellationToken::new()).await.is_err());
        for broken in [
            page_body(serde_json::json!([{"id":"gid://gitlab/Milestone/51","title":"Impossible","state":"active","dueDate":null,"stats":{"totalIssuesCount":1,"closedIssuesCount":2}}]),None),
            page_body(serde_json::json!([{"id":"gid://gitlab/Iteration/51","title":"Wrong type","state":"active","dueDate":null,"stats":null}]),None),
            serde_json::json!({"data":{"project":{"fullPath":"team/other","milestones":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}),
            serde_json::json!({"data":{"project":null}}),
            serde_json::json!({"data":{"project":null},"errors":[{"message":"denied"}]}),
        ] {
            let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(broken.clone(),None)]);
            assert!(read(&client,&context,&ForgeIssueRead::Milestones {state:ForgeMilestoneFilter::All,page:1},&CancellationToken::new()).await.is_err(),"{broken}");
        }
        // Cached pages are untrusted: impossible counts, malformed milestones and repeated rows are rejected before presentation.
        let summary=|id:&str,due:Option<&str>,progress:Option<ForgeMilestoneProgress>| ForgeMilestoneSummary {milestone:ForgeIssueMilestone {id:id.into(),title:"x".into(),state:ForgeMilestoneState::Open,due_date:due.map(str::to_owned)},progress};
        let read_intent=ForgeIssueRead::Milestones {state:ForgeMilestoneFilter::All,page:1};
        let cached=|items:Vec<ForgeMilestoneSummary>| ForgeIssueData::Milestones(ForgeIssuePage {items,next_page:None,truncated:false});
        assert!(validate_data(&context,&read_intent,&cached(vec![summary("1",Some("2026-02-28"),Some(ForgeMilestoneProgress {total:1,closed:1}))])).is_ok());
        for broken in [
            vec![summary("1",None,Some(ForgeMilestoneProgress {total:1,closed:2}))],
            vec![summary("",None,None)],
            vec![summary("1",Some("2026-02-30"),None)],
            vec![summary("1",Some("2026-2-3"),None)],
            vec![summary("1",None,None),summary("1",None,None)],
        ] {assert!(validate_data(&context,&read_intent,&cached(broken.clone())).is_err(),"{broken:?}");}
    }
    #[tokio::test]
    async fn cached_issue_list_and_detail_reject_malformed_milestones() {
        for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
            let mut item=issue_body(provider);
            item["milestone"]=if provider==ForgeKind::Github {serde_json::json!({"id":5,"title":"Sprint","state":"open","due_on":null})} else {serde_json::json!({"id":5,"title":"Sprint","state":"active","due_date":null})};
            let list=if provider==ForgeKind::Github {serde_json::json!({"items":[item],"total_count":1,"incomplete_results":false})} else {serde_json::json!([item])};
            let (client,context)=fixture(provider,vec![response(repository_body(provider),None),response(list,None)]);
            let intent=ForgeIssueRead::List {query:query(provider),page:1};
            let ForgeIssueData::List(page)=read(&client,&context,&intent,&CancellationToken::new()).await.unwrap() else {panic!("list")};
            let detail=ForgeIssueRead::Detail {handle:page.items[0].handle.clone()};
            validate_data(&context,&intent,&ForgeIssueData::List(page.clone())).unwrap();
            validate_data(&context,&detail,&ForgeIssueData::Detail(page.items[0].clone())).unwrap();
            for change in [(|m:&mut ForgeIssueMilestone| m.id=String::new()) as fn(&mut ForgeIssueMilestone),|m|m.due_date=Some("2026-02-30".into()),|m|m.title=String::new(),|m|m.id="05".into()] {
                let mut broken=page.clone();change(broken.items[0].milestone.as_mut().unwrap());
                assert!(validate_data(&context,&intent,&ForgeIssueData::List(broken.clone())).is_err(),"{provider:?} list {:?}",broken.items[0].milestone);
                assert!(validate_data(&context,&detail,&ForgeIssueData::Detail(broken.items[0].clone())).is_err(),"{provider:?} detail {:?}",broken.items[0].milestone);
            }
        }
    }
    #[tokio::test]
    async fn cross_repository_search_results_and_reused_native_numbers_are_rejected() {
        for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
            let mut item=issue_body(provider);
            if provider==ForgeKind::Github {item["repository_url"]="https://forge.fixture.invalid/api/v3/repos/other/repo".into();}
            else {item["project_id"]=18.into();}
            let list=if provider==ForgeKind::Github {serde_json::json!({"items":[item],"total_count":1,"incomplete_results":false})} else {serde_json::json!([item])};
            let (client,context)=fixture(provider,vec![response(repository_body(provider),None),response(list,None)]);
            assert!(read(&client,&context,&ForgeIssueRead::List {query:query(provider),page:1},&CancellationToken::new()).await.is_err());
        }
    }
    #[tokio::test]
    async fn browser_paging_rejects_off_origin_repository_filter_and_repeated_continuations() {
        for link in [
            "<https://attacker.invalid/api/v4/projects/17/issues?page=2&per_page=50>; rel=\"next\"",
            "<https://forge.fixture.invalid/api/v4/projects/18/issues?page=2&per_page=50>; rel=\"next\"",
            "<https://forge.fixture.invalid/api/v4/projects/17/issues?page=1&per_page=50>; rel=\"next\"",
            "<https://forge.fixture.invalid/api/v4/projects/17/issues?page=2&per_page=20>; rel=\"next\"",
        ] {
            let (client,_)=fixture(ForgeKind::Gitlab,vec![response(serde_json::json!([]),Some(link))]);
            assert!(request_rest_page::<Value>(&client,ApiRequest::get("projects/17/issues"),"",1,50,&CancellationToken::new()).await.is_err());
            assert_eq!(client.requests.lock().len(),1);
        }
        let (client,_)=fixture(ForgeKind::Gitlab,vec![response(serde_json::json!([{"id":1}]),Some("<https://forge.fixture.invalid/api/v4/projects/17/issues?page=2&per_page=50>; rel=\"next\""))]);
        let page=request_rest_page::<Value>(&client,ApiRequest::get("projects/17/issues"),"",1,50,&CancellationToken::new()).await.unwrap();
        assert_eq!(page.next_page,Some(2));assert!(!page.truncated);
        let (client,_)=fixture(ForgeKind::Gitlab,vec![response(serde_json::json!([]),Some("<https://forge.fixture.invalid/api/v4/projects/17/issues?page=21&per_page=50>; rel=\"next\""))]);
        let page=request_rest_page::<Value>(&client,ApiRequest::get("projects/17/issues"),"",20,50,&CancellationToken::new()).await.unwrap();
        assert!(page.next_page.is_none());assert!(page.truncated);
    }
    #[tokio::test]
    async fn browser_paging_rejects_duplicate_headers_and_conflicting_relations() {
        const NEXT: &str = "<https://forge.fixture.invalid/api/v4/projects/17/issues?page=2&per_page=50>";
        for values in [vec!["", "2"],vec!["2", ""],vec!["2", "2"],vec!["2", "3"]] {
            let mut reply=response(serde_json::json!([]),None).unwrap();
            for value in values {reply.headers.append("x-next-page",value.parse().unwrap());}
            let (client,_)=fixture(ForgeKind::Gitlab,vec![Ok(reply)]);
            assert!(request_rest_page::<Value>(&client,ApiRequest::get("projects/17/issues"),"",1,50,&CancellationToken::new()).await.is_err());
        }
        for relations in ["rel=\"next\"; rel=\"next\"","rel=\"prev\"; rel=\"next\"","rel=\"next\"; REL=\"prev\""] {
            let (client,_)=fixture(ForgeKind::Gitlab,vec![response(serde_json::json!([]),Some(&format!("{NEXT}; {relations}")))]);
            assert!(request_rest_page::<Value>(&client,ApiRequest::get("projects/17/issues"),"",1,50,&CancellationToken::new()).await.is_err());
        }
        for (relation,header,valid,next) in [("next","",false,None),("prev","2",false,None),("next","3",false,None),("next","2",true,Some(2)),("prev","",true,None)] {
            let mut reply=response(serde_json::json!([]),Some(&format!("{NEXT}; rel=\"{relation}\""))).unwrap();
            reply.headers.insert("x-next-page",header.parse().unwrap());
            let (client,_)=fixture(ForgeKind::Gitlab,vec![Ok(reply)]);
            let result=request_rest_page::<Value>(&client,ApiRequest::get("projects/17/issues"),"",1,50,&CancellationToken::new()).await;
            if valid {let page=result.unwrap();assert_eq!(page.next_page,next);assert!(!page.truncated);} else {assert!(result.is_err());}
        }
        for (header,next) in [("2",Some(2)),("",None)] {
            let mut reply=response(serde_json::json!([]),None).unwrap();
            reply.headers.insert("x-next-page",header.parse().unwrap());
            let (client,_)=fixture(ForgeKind::Gitlab,vec![Ok(reply)]);
            let page=request_rest_page::<Value>(&client,ApiRequest::get("projects/17/issues"),"",1,50,&CancellationToken::new()).await.unwrap();
            assert_eq!(page.next_page,next);assert!(!page.truncated);
        }
    }

    #[tokio::test]
    async fn unavailable_relations_never_masquerade_as_supported_empty_lists() {
        for error in [ForgeError::NotFound("endpoint absent".into()),ForgeError::PermissionDenied("tier or permission".into()),ForgeError::Unsupported("not supported".into())] {
            let (client,context)=fixture(ForgeKind::Github,vec![response(repository_body(ForgeKind::Github),None),Err(error)]);
            let repository=Repository {native:crate::origins::parse_repository_response(&client.origin,&RepositorySelector::Stable(context.repository.id.clone()),&repository_body(ForgeKind::Github),1).unwrap().repository,api:"repos/team/repo-name".into(),hierarchy_write:unknown_hierarchy_write(),hierarchy_role:unknown_hierarchy_write()};
            let handle=issue(&client,&context,&repository,&issue_body(ForgeKind::Github)).unwrap().handle;
            let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
            assert!(!matches!(value.support,ForgeFeatureSupport::Supported));assert!(value.page.items.is_empty());
        }
    }
    #[tokio::test]
    async fn gitlab_resource_events_and_notes_decode_as_timeline_not_html() {
        for stream in [ForgeIssueTimelineStream::Discussion,ForgeIssueTimelineStream::Labels,ForgeIssueTimelineStream::Milestones,ForgeIssueTimelineStream::State] {
            let value=serde_json::json!({"id":33,"created_at":"2026-01-01T00:00:00Z","body":"<script>untrusted</script>","system":false,"action":"add","state":"closed","label":{"name":"bug"},"author":{"id":4,"username":"native"},"user":{"id":4,"username":"native"}});
            let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(serde_json::json!([value]),None)]);
            let repository=Repository {native:crate::origins::parse_repository_response(&client.origin,&RepositorySelector::Stable(context.repository.id.clone()),&repository_body(ForgeKind::Gitlab),1).unwrap().repository,api:"projects/17".into(),hierarchy_write:unknown_hierarchy_write(),hierarchy_role:unknown_hierarchy_write()};
            let handle=issue(&client,&context,&repository,&issue_body(ForgeKind::Gitlab)).unwrap().handle;
            let ForgeIssueData::Timeline(value)=read(&client,&context,&ForgeIssueRead::Timeline {handle,stream,page:1},&CancellationToken::new()).await.unwrap() else {panic!("timeline")};
            assert_eq!(value.items[0].author.as_ref().unwrap().login,"native");assert_eq!(value.items[0].body.as_deref(),Some("<script>untrusted</script>"));
        }
    }
    #[tokio::test]
    async fn native_search_total_count_preserves_provider_cap_without_next_link() {
        for (total,incomplete,limited) in [(1001,false,true),(1000,false,false),(12,false,false),(12,true,true)] {
            let body=serde_json::json!({"total_count":total,"incomplete_results":incomplete,"items":[]});
            let (client,context)=fixture(ForgeKind::Github,vec![response(repository_body(ForgeKind::Github),None),response(body,None)]);
            let ForgeIssueData::List(page)=read(&client,&context,&ForgeIssueRead::List {query:query(ForgeKind::Github),page:20},&CancellationToken::new()).await.unwrap() else {panic!("list")};
            assert_eq!(page.truncated,limited);assert_eq!(page.next_page,None);
        }
        for total in [serde_json::json!(-1),serde_json::json!("1001"),serde_json::json!(1.5),Value::Null] {
            let (client,_)=fixture(ForgeKind::Github,vec![response(serde_json::json!({"total_count":total,"incomplete_results":false,"items":[]}),None)]);
            assert!(request_rest_page::<Value>(&client,ApiRequest::get("search/issues"),"/items",1,50,&CancellationToken::new()).await.is_err());
        }
    }
    #[tokio::test]
    async fn gitlab_list_all_links_filter_before_bounded_presentation_paging() {
        for (count,ordinal,expected,next,supported,limited) in [(3,1,0,None,false,false),(51,1,1,None,true,false),(103,1,50,Some(2),true,false),(103,2,3,None,true,false),(1051,20,50,None,true,true)] {
            let links:Vec<Value>=(0..count).map(|index|serde_json::json!({"id":100+index,"iid":100+index,"project_id":17,"title":format!("Native edge {index}"),"web_url":format!("https://forge.fixture.invalid/team/repo-name/-/issues/{}",100+index),"link_type":if index<50 {"relates_to"} else {"blocks"}})).collect();
            let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(serde_json::json!(links),None)]);
            let repository=Repository {native:crate::origins::parse_repository_response(&client.origin,&RepositorySelector::Stable(context.repository.id.clone()),&repository_body(ForgeKind::Gitlab),1).unwrap().repository,api:"projects/17".into(),hierarchy_write:unknown_hierarchy_write(),hierarchy_role:unknown_hierarchy_write()};
            let handle=issue(&client,&context,&repository,&issue_body(ForgeKind::Gitlab)).unwrap().handle;
            let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Blocking,page:ordinal},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
            assert_eq!(value.page.items.len(),expected);assert_eq!(value.page.next_page,next);assert_eq!(value.page.truncated,limited);
            assert_eq!(matches!(value.support,ForgeFeatureSupport::Supported),supported);
            assert!(client.requests.lock()[1].is_empty(),"list-all request must not invent provider page arguments");
        }
        for error in [ForgeError::NotFound("absent".into()),ForgeError::PermissionDenied("tier denied".into()),ForgeError::Unsupported("tier absent".into())] {
            let (client,context)=fixture(ForgeKind::Gitlab,vec![Err(error)]);
            let repository=Repository {native:crate::origins::parse_repository_response(&client.origin,&RepositorySelector::Stable(context.repository.id.clone()),&repository_body(ForgeKind::Gitlab),1).unwrap().repository,api:"projects/17".into(),hierarchy_write:unknown_hierarchy_write(),hierarchy_role:unknown_hierarchy_write()};
            let value=gitlab_links(&client,&context,&repository,"7",ForgeIssueRelationKind::Blocking,1,&CancellationToken::new()).await.unwrap();
            assert!(!matches!(value.support,ForgeFeatureSupport::Supported));assert!(value.page.items.is_empty());
        }
    }
    fn snapshot_handle(client:&Fixture,context:&ForgeCacheContext,provider:ForgeKind)->ForgeResourceHandle {
        let repository=Repository {native:crate::origins::parse_repository_response(&client.origin,&RepositorySelector::Stable(context.repository.id.clone()),&repository_body(provider),1).unwrap().repository,api:if provider==ForgeKind::Github {"repos/team/repo-name"} else {"projects/17"}.into(),hierarchy_write:unknown_hierarchy_write(),hierarchy_role:unknown_hierarchy_write()};
        issue(client,context,&repository,&issue_body(provider)).unwrap().handle
    }
    fn gitlab_children_body(permission:Value,next:Option<&str>,child:u32)->Value {
        serde_json::json!({"data":{"namespace":{"workItem":{"id":"gid://gitlab/WorkItem/91","iid":"7","namespace":{"fullPath":"team/repo-name"},"userPermissions":permission,"widgets":[{"__typename":"WorkItemWidgetHierarchy","children":{"nodes":[{"id":format!("gid://gitlab/WorkItem/{child}"),"iid":child.to_string(),"title":"Readable child","webUrl":format!("https://forge.fixture.invalid/team/repo-name/-/issues/{child}"),"namespace":{"fullPath":"team/repo-name"}}],"pageInfo":{"hasNextPage":next.is_some(),"endCursor":next}}}]}}}})
    }
    #[tokio::test]
    async fn hierarchy_read_visibility_is_independent_from_gitlab_parent_write_permission() {
        for (permission,state) in [
            (serde_json::json!({"adminParentLink":true}),"allowed"),
            (serde_json::json!({"adminParentLink":false}),"denied"),
            (serde_json::json!({"adminParentLink":null}),"unknown"),
            (serde_json::json!({"updateWorkItem":true,"adminWorkItem":true}),"unknown"),
            (serde_json::json!({"adminParentLink":"true"}),"unknown"),
            (Value::Null,"unknown"),
        ] {
            let (mut client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(gitlab_children_body(permission,None,92),None)]);
            client.set_verified_scopes(&context,&["api"]);
            let handle=snapshot_handle(&client,&context,ForgeKind::Gitlab);
            let intent=ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1};
            let data=read(&client,&context,&intent,&CancellationToken::new()).await.unwrap();
            validate_data(&context,&intent,&data).unwrap();
            let ForgeIssueData::Relations(value)=data else {panic!("relations")};
            assert_eq!(value.support,ForgeFeatureSupport::Supported);assert_eq!(value.permission,ForgeAccountPermission::Allowed);
            assert_eq!(serde_json::to_value(&value.write_permission).unwrap()["state"],state);
            assert_eq!(value.page.items.len(),1);assert_eq!(value.page.items[0].target.account,context.account);
            assert_eq!(value.page.items[0].target.repository,context.repository.id);assert_eq!(value.page.next_page,None);
            assert_eq!(client.requests.lock().len(),2,"Permission shares the existing hierarchy read.");
        }
    }
    #[tokio::test]
    async fn hierarchy_gitlab_role_cannot_substitute_for_verified_token_scope() {
        for (scopes,state) in [(Some(vec!["api"]),"allowed"),(Some(vec!["read_api"]),"denied"),(Some(Vec::new()),"unknown"),(Some(vec!["api!"]),"unknown"),(None,"unknown")] {
            let body=gitlab_children_body(serde_json::json!({"adminParentLink":true}),None,92);
            let (mut client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(body,None)]);
            if let Some(scopes)=scopes {client.set_verified_scopes(&context,&scopes);}
            let handle=snapshot_handle(&client,&context,ForgeKind::Gitlab);
            let intent=ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1};
            let data=read(&client,&context,&intent,&CancellationToken::new()).await.unwrap();
            validate_data(&context,&intent,&data).unwrap();
            let ForgeIssueData::Relations(value)=data else {panic!("relations")};
            assert_eq!(value.permission,ForgeAccountPermission::Allowed);
            assert_eq!(serde_json::to_value(value.write_permission).unwrap()["state"],state);
            assert_eq!(value.page.items[0].target.resource,ForgeResourceId::Gitlab {id:"92".into(),number:Some("92".into())});
            assert_eq!(client.requests.lock().len(),2,"Native grant evidence must not add scope introspection to hierarchy reads.");
        }
    }
    #[tokio::test]
    async fn hierarchy_bare_gitlab_pat_requires_active_matching_user_and_api_grant() {
        for (field,replacement,user,state) in [
            ("scopes",serde_json::json!(["api"]),Some(7),"allowed"),
            ("scopes",serde_json::json!(["read_api"]),Some(7),"denied"),
            ("scopes",serde_json::json!(["api"]),Some(8),"unknown"),
            ("active",serde_json::json!(false),None,"unknown"),
            ("revoked",serde_json::json!(true),None,"unknown"),
            ("scopes",Value::Null,None,"unknown"),
            ("scopes",serde_json::json!(["api!"]),None,"unknown"),
        ] {
            let mut token=serde_json::json!({"id":1,"user_id":7,"active":true,"revoked":false,"scopes":["api"]});
            token[field]=replacement;
            let mut replies=vec![response(repository_body(ForgeKind::Gitlab),None),response(gitlab_children_body(serde_json::json!({"adminParentLink":true}),None,92),None),response(token,None)];
            if let Some(user)=user {replies.push(response(serde_json::json!({"id":user,"username":"actor"}),None));}
            let (mut client,context)=fixture(ForgeKind::Gitlab,replies);client.bare=true;
            let handle=snapshot_handle(&client,&context,ForgeKind::Gitlab);
            let intent=ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1};
            let data=read(&client,&context,&intent,&CancellationToken::new()).await.unwrap();
            validate_data(&context,&intent,&data).unwrap();
            let ForgeIssueData::Relations(value)=data else {panic!("relations")};
            assert_eq!(value.permission,ForgeAccountPermission::Allowed);
            assert_eq!(serde_json::to_value(value.write_permission).unwrap()["state"],state);
            assert_eq!(value.page.items[0].target.resource,ForgeResourceId::Gitlab {id:"92".into(),number:Some("92".into())});
            assert!(client.responses.lock().is_empty(),"The complete required provider evidence must be consumed.");
        }
    }
    #[tokio::test]
    async fn hierarchy_missing_gitlab_permission_schema_preserves_readable_children_as_unknown() {
        let body=gitlab_children_body(serde_json::json!({"adminParentLink":true}),None,92);
        let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),Err(ForgeError::Unsupported("This deployment does not expose the requested GraphQL schema fields or types.".into())),response(body,None)]);
        let handle=snapshot_handle(&client,&context,ForgeKind::Gitlab);
        let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
        assert_eq!(value.permission,ForgeAccountPermission::Allowed);assert_eq!(value.page.items.len(),1);
        assert!(matches!(value.write_permission,ForgeAccountPermission::Unknown {..}),"Unrequested fields in a read-only response are never permission evidence.");
        assert_eq!(client.requests.lock().len(),3,"Only a known schema field failure gets one extra read.");
    }
    #[tokio::test]
    async fn hierarchy_gitlab_does_not_retry_permission_tier_or_complexity_failures() {
        for error in [ForgeError::PermissionDenied("Permission denied".into()),ForgeError::Unsupported("Complexity limit".into()),ForgeError::Unsupported("Tier unavailable".into())] {
            let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),Err(error)]);let handle=snapshot_handle(&client,&context,ForgeKind::Gitlab);
            let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
            assert!(matches!(value.write_permission,ForgeAccountPermission::Unknown {..}));assert!(value.page.items.is_empty());assert_eq!(client.requests.lock().len(),2);
        }
    }
    #[tokio::test]
    async fn hierarchy_github_repo_scope_allows_private_repository_with_exact_parent_evidence() {
        let mut repo=github_permission_repository(&["repo"]).unwrap();let mut value:Value=repo.json().unwrap();value["private"]=true.into();value["visibility"]="private".into();repo.body=crate::transport::ApiBody::Bytes(serde_json::to_vec(&value).unwrap());
        let (client,context)=fixture(ForgeKind::Github,vec![Ok(repo),response(serde_json::json!([]),None),response(issue_body(ForgeKind::Github),None)]);let handle=snapshot_handle(&client,&context,ForgeKind::Github);
        let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
        assert_eq!(value.permission,ForgeAccountPermission::Allowed);assert_eq!(value.write_permission,ForgeAccountPermission::Allowed);assert_eq!(client.requests.lock().len(),3);
    }

    #[tokio::test]
    async fn hierarchy_gitlab_paging_keeps_parent_identity_and_current_page_write_evidence() {
        for (permission,state) in [(serde_json::json!({"adminParentLink":false}),"denied"),(Value::Null,"unknown"),(serde_json::json!({"adminParentLink":true}),"allowed")] {
            let first=gitlab_children_body(serde_json::json!({"adminParentLink":true}),Some("cursor-1"),92);
            let second=gitlab_children_body(permission.clone(),None,93);
            let (mut client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(first,None),response(second,None)]);
            client.set_verified_scopes(&context,&["api"]);
            let handle=snapshot_handle(&client,&context,ForgeKind::Gitlab);
            let intent=ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:2};
            let data=read(&client,&context,&intent,&CancellationToken::new()).await.unwrap();validate_data(&context,&intent,&data).unwrap();
            let ForgeIssueData::Relations(value)=data else {panic!("relations")};
            assert_eq!(serde_json::to_value(&value.write_permission).unwrap()["state"],state);
            assert_eq!(value.page.items.len(),1);assert_eq!(value.page.items[0].target.resource,ForgeResourceId::Gitlab {id:"93".into(),number:Some("93".into())});
            assert_eq!(value.page.next_page,None);assert!(!value.page.truncated);
            assert_eq!(client.requests.lock().len(),3,"Replay uses each native page exactly once.");
        }
        for pointer in ["/data/namespace/workItem/id","/data/namespace/workItem/iid","/data/namespace/workItem/namespace/fullPath"] {
            let first=gitlab_children_body(serde_json::json!({"adminParentLink":true}),Some("cursor-1"),92);
            let mut second=gitlab_children_body(serde_json::json!({"adminParentLink":true}),None,93);
            *second.pointer_mut(pointer).unwrap()=serde_json::json!("another-parent-or-project");
            let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(first,None),response(second,None)]);
            let handle=snapshot_handle(&client,&context,ForgeKind::Gitlab);
            assert!(read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:2},&CancellationToken::new()).await.is_err(),"Every page must prove the selected parent and repository.");
        }
    }
    #[tokio::test]
    async fn hierarchy_gitlab_rejects_partial_data_repeated_cursors_and_missing_pages() {
        let allowed=serde_json::json!({"adminParentLink":true});
        let mut partial=gitlab_children_body(allowed.clone(),None,92);partial["errors"]=serde_json::json!([{"message":"Permission unresolved"}]);
        let repeated=gitlab_children_body(allowed.clone(),Some("cursor-1"),93);
        for (pages,ordinal) in [(vec![partial],1),(vec![gitlab_children_body(allowed.clone(),Some("cursor-1"),92),repeated],2),(vec![gitlab_children_body(allowed,None,92)],2)] {
            let mut replies=vec![response(repository_body(ForgeKind::Gitlab),None)];replies.extend(pages.into_iter().map(|body|response(body,None)));
            let (client,context)=fixture(ForgeKind::Gitlab,replies);let handle=snapshot_handle(&client,&context,ForgeKind::Gitlab);
            assert!(read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:ordinal},&CancellationToken::new()).await.is_err());
        }
    }

    fn github_permission_repository(scopes:&[&str])->Result<ApiResponse,ForgeError> {
        let mut value=repository_body(ForgeKind::Github);value["permissions"]=serde_json::json!({"triage":true,"push":false,"maintain":false,"admin":false});value["archived"]=false.into();value["private"]=false.into();value["visibility"]="public".into();
        let mut response=response(value,None).unwrap();
        for scopes in scopes {response.headers.append("x-oauth-scopes",scopes.parse().unwrap());}
        Ok(response)
    }
    fn github_app_installation()->Value {
        serde_json::json!({"id":42,"app_id":314,"client_id":"Iv1.fixture","app_slug":"fixture-app","repository_selection":"selected","permissions":{"issues":"write","metadata":"read"},"suspended_at":null,"suspended_by":null})
    }

    fn github_app_repository()->Value {
        let mut value=repository_body(ForgeKind::Github);
        value["archived"]=false.into();
        value["permissions"]=serde_json::json!({"pull":true,"push":true,"admin":false});
        value
    }

    #[tokio::test]
    async fn hierarchy_github_app_current_write_grant_allows_documented_roles_without_classic_scopes() {
        for permissions in [
            serde_json::json!({"pull":true,"triage":true,"push":false,"admin":false}),
            serde_json::json!({"pull":true,"push":true,"admin":false}),
            serde_json::json!({"pull":true,"push":true,"maintain":true,"admin":false}),
            serde_json::json!({"pull":true,"push":true,"admin":true}),
        ] {
            for scopes in [vec![],vec![""]] {
                let mut repository=github_app_repository();repository["permissions"]=permissions.clone();
                let mut initial=response(repository.clone(),None).unwrap();
                for scope in scopes {initial.headers.insert("x-oauth-scopes",scope.parse().unwrap());}
                let mut installation=github_app_installation();installation.as_object_mut().unwrap().remove("client_id");
                let (mut client,context)=fixture(ForgeKind::Github,vec![Ok(initial),response(serde_json::json!([issue_body(ForgeKind::Github)]),None),response(serde_json::json!({"total_count":1,"installations":[installation]}),None),response(serde_json::json!({"total_count":1,"repositories":[repository]}),None),response(issue_body(ForgeKind::Github),None)]);
                client.set_github_app(&context);
                let handle=snapshot_handle(&client,&context,ForgeKind::Github);
                let intent=ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1};
                let data=read(&client,&context,&intent,&CancellationToken::new()).await.unwrap();validate_data(&context,&intent,&data).unwrap();
                let ForgeIssueData::Relations(value)=data else {panic!("relations")};
                assert_eq!(value.permission,ForgeAccountPermission::Allowed);assert_eq!(value.page.items.len(),1);
                assert_eq!(value.write_permission,ForgeAccountPermission::Allowed);
                assert_eq!(*client.paths.lock(),["repositories/17","repos/team/repo-name/issues/7/sub_issues","user/installations","user/installations/42/repositories","repos/team/repo-name/issues/7"]);
                assert!(client.responses.lock().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn hierarchy_github_app_incomplete_readonly_suspended_and_foreign_proof_preserves_children() {
        for case in ["read","missing_issues","malformed_issues","missing_permissions","suspended","missing_suspension","foreign_installation","mixed_app","mixed_client","invalid_app","invalid_client","foreign_repository","foreign_node","readonly_role","missing_role","partial_role","archived","unavailable","malformed_body"] {
            let mut installation=github_app_installation();let mut repository=github_app_repository();
            let mut extra=None;let mut membership=true;let mut state="unknown";
            match case {
                "read"=>{installation["permissions"]["issues"]="read".into();state="denied";},
                "missing_issues"=>{installation["permissions"].as_object_mut().unwrap().remove("issues");state="denied";},
                "malformed_issues"=>installation["permissions"]["issues"]=true.into(),
                "missing_permissions"=>{installation.as_object_mut().unwrap().remove("permissions");},
                "suspended"=>{installation["suspended_at"]="2026-01-01T00:00:00Z".into();installation["suspended_by"]=serde_json::json!({"id":7});membership=false;state="denied";},
                "missing_suspension"=>{installation.as_object_mut().unwrap().remove("suspended_at");membership=false;},
                "foreign_installation"=>{installation["id"]=43.into();membership=false;state="denied";},
                "mixed_app"|"mixed_client"=>{let mut other=installation.clone();other["id"]=43.into();if case=="mixed_app" {other["app_id"]=315.into();} else {other["client_id"]="Iv1.other".into();}extra=Some(other);membership=false;},
                "invalid_app"=>{installation["app_id"]=0.into();membership=false;},
                "invalid_client"=>{installation["client_id"]=Value::Null;membership=false;},
                "foreign_repository"=>{repository["id"]=18.into();repository["node_id"]="R_18".into();state="denied";},
                "foreign_node"=>repository["node_id"]="R_other".into(),
                "readonly_role"=>{repository["permissions"]=serde_json::json!({"pull":true,"triage":false,"push":false,"admin":false});state="denied";},
                "missing_role"=>{repository.as_object_mut().unwrap().remove("permissions");},
                "partial_role"=>repository["permissions"]=serde_json::json!({"pull":true}),
                "archived"=>{repository["archived"]=true.into();state="denied";},
                "unavailable"|"malformed_body"=>membership=false,
                _=>unreachable!(),
            }
            let mut installations=vec![installation];if let Some(extra)=extra {installations.push(extra);}
            let proof=match case {
                "unavailable"=>Err(ForgeError::NotFound("fixture endpoint unavailable".into())),
                "malformed_body"=>response(serde_json::json!({"installations":true}),None),
                _=>response(serde_json::json!({"total_count":installations.len(),"installations":installations}),None),
            };
            let mut replies=vec![response(github_app_repository(),None),response(serde_json::json!([issue_body(ForgeKind::Github)]),None),proof];
            if membership {replies.push(response(serde_json::json!({"total_count":1,"repositories":[repository]}),None));}
            let (mut client,context)=fixture(ForgeKind::Github,replies);client.set_github_app(&context);
            let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
            assert_eq!(value.permission,ForgeAccountPermission::Allowed,"{case}");assert_eq!(value.page.items.len(),1,"{case}");
            assert_eq!(serde_json::to_value(value.write_permission).unwrap()["state"],state,"{case}");
            assert_eq!(client.requests.lock().len(),if membership {4} else {3},"{case}: no exact-parent lookup without a grant");
            assert!(client.responses.lock().is_empty(),"{case}");
        }
    }

    #[tokio::test]
    async fn hierarchy_github_classic_grant_accepts_higher_roles_with_optional_triage_omitted() {
        // These are deterministic role-parser controls, not captured live responses.
        for permissions in [serde_json::json!({"pull":true,"push":true,"admin":false}),serde_json::json!({"maintain":true}),serde_json::json!({"admin":true}),serde_json::json!({"triage":false,"push":true})] {
            let mut repository=github_app_repository();repository["permissions"]=permissions;
            let mut initial=response(repository,None).unwrap();initial.headers.insert("x-oauth-scopes","repo".parse().unwrap());
            let (client,context)=fixture(ForgeKind::Github,vec![Ok(initial),response(serde_json::json!([]),None),response(issue_body(ForgeKind::Github),None)]);
            let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
            assert_eq!(value.write_permission,ForgeAccountPermission::Allowed);assert_eq!(client.requests.lock().len(),3);
        }
    }

    #[tokio::test]
    async fn hierarchy_github_app_prepare_rechecks_fresh_grant_without_dispatch_or_cache() {
        let mut child_body=issue_body(ForgeKind::Github);child_body["id"]=92.into();child_body["node_id"]="I_92".into();child_body["number"]=8.into();child_body["html_url"]="https://forge.fixture.invalid/team/repo-name/issues/8".into();
        let mut replies=Vec::new();
        for grant in ["write","read"] {
            let mut installation=github_app_installation();installation["permissions"]["issues"]=grant.into();
            replies.extend([response(github_app_repository(),None),response(issue_body(ForgeKind::Github),None),response(github_app_repository(),None),response(serde_json::json!([]),None),response(serde_json::json!({"total_count":1,"installations":[installation]}),None),response(serde_json::json!({"total_count":1,"repositories":[github_app_repository()]}),None)]);
            if grant=="write" {replies.extend([response(issue_body(ForgeKind::Github),None),response(child_body.clone(),None)]);}
        }
        let (mut client,context)=fixture(ForgeKind::Github,replies);client.set_github_app(&context);
        let target=snapshot_handle(&client,&context,ForgeKind::Github);
        let mut child=target.clone();child.resource=ForgeResourceId::Github {id:"92".into(),node_id:Some("I_92".into()),number:Some("8".into())};child.web_url="https://forge.fixture.invalid/team/repo-name/issues/8".into();
        let mutation=ForgeIssueMutation::AddSubIssue {child};let payload=ForgeMutationPayload::Issue {mutation:mutation.clone()};
        let op=ForgeMutationIdentity {operation_id:"019a12a0-0000-7000-8000-000000000177".into(),command_id:"app-child".into(),subject:ForgeApprovalSubject::RepositoryHuman {repository:context.repository.clone()},owner:ForgeMutationOwner::Rpc {session_id:"fixture".into()},actor:ForgeActingIdentity {origin:context.repository.origin.clone(),account:context.account.clone(),user_id:"7".into(),login:"actor".into(),authorization_generation:context.authorization_generation,binding_generation:context.binding_generation},context:context.clone(),target,payload_digest:crate::mutations::payload_digest(&payload).unwrap(),payload,precondition:ForgeMutationPrecondition::UpdatedAt {value:"2026-01-02T00:00:00Z".into()}};
        let prepared=crate::issue_writes::prepare(&client,&op,&mutation,&CancellationToken::new()).await.unwrap();
        assert!(prepared.is_mutation());
        assert!(matches!(crate::issue_writes::prepare(&client,&op,&mutation,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
        assert_eq!(client.paths.lock().iter().filter(|path|path.as_str()=="user/installations").count(),2);
        assert!(client.responses.lock().is_empty());
    }

    #[tokio::test]
    async fn github_app_helper_binds_full_context_and_ordinary_reads_do_not_discover_installations() {
        let (mut client,context)=fixture(ForgeKind::Github,Vec::new());client.set_github_app(&context);
        for field in ["account","generation","binding","repository","origin","revision","ca"] {
            let mut changed=context.clone();
            match field {
                "account"=>changed.account=ForgeAccountId("019a12a0-0000-7000-8000-000000000099".into()),
                "generation"=>changed.authorization_generation+=1,
                "binding"=>changed.binding_generation=Some(2),
                "repository"=>changed.repository.id=StableRepositoryId::Github {repository_id:"18".into(),node_id:"R_18".into()},
                "origin"=>changed.repository.origin=ForgeOriginId("https://other.fixture.invalid".into()),
                "revision"=>changed.origin_revision+=1,
                "ca"=>changed.ca_policy=Some(ForgeCaPolicyRef("other".into())),
                _=>unreachable!(),
            }
            assert!(github_installation_permission(&client,&changed,&CancellationToken::new()).await.is_err(),"{field}");
        }
        assert!(client.requests.lock().is_empty());
        let (mut client,context)=fixture(ForgeKind::Github,vec![response(github_app_repository(),None),response(serde_json::json!({"total_count":1,"incomplete_results":false,"items":[issue_body(ForgeKind::Github)]}),None)]);client.set_github_app(&context);
        assert!(matches!(read(&client,&context,&ForgeIssueRead::List {query:query(ForgeKind::Github),page:1},&CancellationToken::new()).await.unwrap(),ForgeIssueData::List(_)));
        assert_eq!(client.requests.lock().len(),2);assert!(!client.paths.lock().iter().any(|path|path.starts_with("user/installations")));
    }

    #[tokio::test]
    async fn hierarchy_github_optional_parent_proof_failures_keep_readable_children() {
        for app in [false,true] {
            for case in ["rate_limited","failed","malformed_json","missing_fields","invalid_repository_url","invalid_web_url","invalid_node","denied","auth","conflict","cancelled"] {
                let mut parent=issue_body(ForgeKind::Github);
                let proof=match case {
                    "rate_limited"=>Err(ForgeError::RateLimited { message: "fixture rate limit".into(), retry_after_ms: None }),
                    "failed"=>Err(ForgeError::Failed("fixture unavailable".into())),
                    "denied"=>Err(ForgeError::PermissionDenied("fixture parent denied".into())),
                    "auth"=>Err(ForgeError::Auth("fixture authority lost".into())),
                    "conflict"=>Err(ForgeError::Conflict("fixture context changed".into())),
                    "cancelled"=>Err(ForgeError::Cancelled("fixture cancelled".into())),
                    "malformed_json"=>{let mut reply=response(parent,None).unwrap();reply.body=crate::transport::ApiBody::Bytes(b"{broken".to_vec());Ok(reply)},
                    _=>{
                        match case {
                            "missing_fields"=>{parent.as_object_mut().unwrap().remove("labels");},
                            "invalid_repository_url"=>parent["repository_url"]="not a URL".into(),
                            "invalid_web_url"=>parent["html_url"]="not a URL".into(),
                            "invalid_node"=>parent["node_id"]="".into(),
                            _=>unreachable!(),
                        }
                        response(parent,None)
                    },
                };
                let initial=if app {response(github_app_repository(),None)} else {github_permission_repository(&["repo"])};
                let mut replies=vec![initial,response(serde_json::json!([issue_body(ForgeKind::Github)]),None)];
                if app {replies.extend([response(serde_json::json!({"total_count":1,"installations":[github_app_installation()]}),None),response(serde_json::json!({"total_count":1,"repositories":[github_app_repository()]}),None)]);}
                replies.push(proof);
                let (mut client,context)=fixture(ForgeKind::Github,replies);if app {client.set_github_app(&context);}
                let handle=snapshot_handle(&client,&context,ForgeKind::Github);
                let intent=ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1};
                let result=read(&client,&context,&intent,&CancellationToken::new()).await;
                match case {
                    "auth"=>assert!(matches!(result,Err(ForgeError::Auth(_)))),
                    "conflict"=>assert!(matches!(result,Err(ForgeError::Conflict(_)))),
                    "cancelled"=>assert!(matches!(result,Err(ForgeError::Cancelled(_)))),
                    _=>{
                        let data=result.unwrap();validate_data(&context,&intent,&data).unwrap();
                        let ForgeIssueData::Relations(value)=data else {panic!("relations")};
                        assert_eq!(value.permission,ForgeAccountPermission::Allowed,"{app}/{case}");assert_eq!(value.support,ForgeFeatureSupport::Supported);assert_eq!(value.page.items.len(),1);
                        if case=="denied" {assert!(matches!(value.write_permission,ForgeAccountPermission::Denied {..}));}
                        else {assert!(matches!(value.write_permission,ForgeAccountPermission::Unknown {..}),"{app}/{case}");}
                    },
                }
                assert_eq!(client.requests.lock().len(),if app {5} else {3},"{app}/{case}: optional proof is not retried");assert!(client.responses.lock().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn hierarchy_github_optional_parent_failure_does_not_hide_native_context_loss() {
        struct RevokedParent {inner:Fixture,parent_request:usize}
        impl ForgeRequester for RevokedParent {
            fn origin(&self)->&ForgeOrigin {self.inner.origin()}
            fn native_account_evidence(&self,context:&ForgeCacheContext)->Result<Option<NativeAccountEvidence<'_>>,ForgeError> {
                if self.inner.requests.lock().len()>=self.parent_request {return Err(ForgeError::Conflict("Fixture parent authority revoked.".into()));}
                self.inner.native_account_evidence(context)
            }
            async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse,ForgeError> {self.inner.request(request,cancel).await}
        }
        for app in [false,true] {
            let mut replies=vec![if app {response(github_app_repository(),None)} else {github_permission_repository(&["repo"])},response(serde_json::json!([issue_body(ForgeKind::Github)]),None)];
            if app {replies.extend([response(serde_json::json!({"total_count":1,"installations":[github_app_installation()]}),None),response(serde_json::json!({"total_count":1,"repositories":[github_app_repository()]}),None)]);}
            replies.push(Err(ForgeError::Failed("fixture optional parent unavailable".into())));
            let (mut inner,context)=fixture(ForgeKind::Github,replies);if app {inner.set_github_app(&context);}
            let handle=snapshot_handle(&inner,&context,ForgeKind::Github);
            let client=RevokedParent {inner,parent_request:if app {5} else {3}};
            assert!(matches!(read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
            assert!(client.inner.responses.lock().is_empty());
        }
    }

    #[tokio::test]
    async fn hierarchy_github_app_exact_parent_and_unavailable_membership_remain_conservative() {
        for field in ["id","node_id","number","repository_url","pull_request"] {
            let mut parent=issue_body(ForgeKind::Github);
            parent[field]=match field {"id"=>92.into(),"node_id"=>"I_other".into(),"number"=>8.into(),"repository_url"=>"https://forge.fixture.invalid/api/v3/repos/other/repo".into(),_=>serde_json::json!({"url":"native-pull"})};
            let (mut client,context)=fixture(ForgeKind::Github,vec![response(github_app_repository(),None),response(serde_json::json!([]),None),response(serde_json::json!({"total_count":1,"installations":[github_app_installation()]}),None),response(serde_json::json!({"total_count":1,"repositories":[github_app_repository()]}),None),response(parent,None)]);client.set_github_app(&context);
            let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            let result=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await;
            if matches!(field,"repository_url"|"pull_request") {
                let ForgeIssueData::Relations(value)=result.unwrap() else {panic!("relations")};assert!(matches!(value.write_permission,ForgeAccountPermission::Unknown {..}));
            } else {assert!(result.is_err(),"{field}");}
        }
        for proof in [Err(ForgeError::PermissionDenied("fixture forbidden".into())),response(serde_json::json!({"repositories":null}),None),response(serde_json::json!({"total_count":10001,"repositories":[github_app_repository()]}),None)] {
            let (mut client,context)=fixture(ForgeKind::Github,vec![response(github_app_repository(),None),response(serde_json::json!([issue_body(ForgeKind::Github)]),None),response(serde_json::json!({"total_count":1,"installations":[github_app_installation()]}),None),proof]);client.set_github_app(&context);
            let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
            assert!(matches!(value.write_permission,ForgeAccountPermission::Unknown {..}));assert_eq!(value.page.items.len(),1);assert_eq!(client.requests.lock().len(),4);
        }
    }

    #[tokio::test]
    async fn github_app_membership_retains_ten_thousand_entries_per_installation() {
        for installation_count in [1usize,2] {
            let installations:Vec<_>=(0..installation_count).map(|offset|{let mut value=github_app_installation();value["id"]=(42+offset).into();value}).collect();
            let mut replies=vec![response(serde_json::json!({"total_count":installation_count,"installations":installations}),None)];
            for installation in 0..installation_count {
                for page in 1..=100 {
                    let mut repositories:Vec<_>=(0..100).map(|index|serde_json::json!({"id":10000+page*100+index})).collect();
                    if installation+1==installation_count && page==100 {repositories[99]=github_app_repository();}
                    let link=(page<100).then(||format!("<https://forge.fixture.invalid/api/v3/user/installations/{}/repositories?per_page=100&page={}>; rel=\"next\"",42+installation,page+1));
                    replies.push(response(serde_json::json!({"total_count":10000,"repositories":repositories}),link.as_deref()));
                }
            }
            let (mut client,context)=fixture(ForgeKind::Github,replies);client.set_github_app(&context);
            client.grant.as_mut().unwrap().installations=(0..installation_count).map(|offset|(42+offset).to_string()).collect();
            let proof=github_installation_permission(&client,&context,&CancellationToken::new()).await.unwrap();
            assert_eq!(proof.repository_access,ForgeAccountPermission::Allowed);assert_eq!(proof.hierarchy_write,ForgeAccountPermission::Allowed);
            assert_eq!(client.requests.lock().len(),1+installation_count*100);assert!(client.responses.lock().is_empty());
        }
    }

    #[tokio::test]
    async fn github_app_helper_follows_bounded_same_endpoint_pages_and_rejects_mixed_app_pages() {
        for foreign_app in [false,true] {
            let mut first=github_app_installation();first["id"]=43.into();
            let mut selected=github_app_installation();if foreign_app {selected["app_id"]=315.into();}
            let mut replies=vec![response(serde_json::json!({"total_count":2,"installations":[first]}),Some("<https://forge.fixture.invalid/api/v3/user/installations?per_page=100&page=2>; rel=\"next\"")),response(serde_json::json!({"total_count":2,"installations":[selected]}),None)];
            if !foreign_app {replies.push(response(serde_json::json!({"total_count":1,"repositories":[github_app_repository()]}),None));}
            let (mut client,context)=fixture(ForgeKind::Github,replies);client.set_github_app(&context);
            let proof=github_installation_permission(&client,&context,&CancellationToken::new()).await.unwrap();
            assert_eq!(matches!(proof.repository_access,ForgeAccountPermission::Allowed),!foreign_app);
            assert_eq!(matches!(proof.hierarchy_write,ForgeAccountPermission::Allowed),!foreign_app);
            assert_eq!(client.requests.lock()[1],vec![("per_page".into(),"100".into()),("page".into(),"2".into())]);
            assert!(client.responses.lock().is_empty());
        }
    }

    #[tokio::test]
    async fn github_app_helper_rejects_authority_loss_after_provider_io_and_method_only_proof() {
        struct RevokedAfterRead(Fixture);
        impl ForgeRequester for RevokedAfterRead {
            fn origin(&self)->&ForgeOrigin {self.0.origin()}
            fn native_account_evidence(&self,context:&ForgeCacheContext)->Result<Option<NativeAccountEvidence<'_>>,ForgeError> {
                if self.0.requests.lock().len()>=2 {return Err(ForgeError::Conflict("Fixture authority revoked after membership.".into()));}
                self.0.native_account_evidence(context)
            }
            async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse,ForgeError> {self.0.request(request,cancel).await}
        }
        let (mut client,context)=fixture(ForgeKind::Github,vec![response(serde_json::json!({"total_count":1,"installations":[github_app_installation()]}),None),response(serde_json::json!({"total_count":1,"repositories":[github_app_repository()]}),None)]);client.set_github_app(&context);
        assert!(matches!(github_installation_permission(&RevokedAfterRead(client),&context,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
        let (mut client,context)=fixture(ForgeKind::Github,Vec::new());client.set_github_app(&context);client.grant.as_mut().unwrap().installations.clear();
        assert!(matches!(github_installation_permission(&client,&context,&CancellationToken::new()).await.unwrap().hierarchy_write,ForgeAccountPermission::Unknown {..}));
        assert!(client.requests.lock().is_empty());
    }

    #[tokio::test]
    async fn hierarchy_github_requires_actual_token_grant_and_triage_not_read_success() {
        for (scopes,state) in [(vec!["repo"],"allowed"),(vec!["read:user, public_repo"],"allowed"),(vec!["read:user"],"denied"),(vec![""],"denied"),(vec![],"unknown"),(vec!["repo","repo"],"unknown"),(vec!["repo,,read:user"],"unknown")] {
            let mut replies=vec![github_permission_repository(&scopes),response(serde_json::json!([issue_body(ForgeKind::Github)]),None)];
            if state=="allowed" {replies.push(response(issue_body(ForgeKind::Github),None));}
            let (client,context)=fixture(ForgeKind::Github,replies);let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            let intent=ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1};
            let data=read(&client,&context,&intent,&CancellationToken::new()).await.unwrap();validate_data(&context,&intent,&data).unwrap();
            let ForgeIssueData::Relations(value)=data else {panic!("relations")};
            assert_eq!(value.support,ForgeFeatureSupport::Supported);assert_eq!(value.permission,ForgeAccountPermission::Allowed);assert_eq!(value.page.items.len(),1);
            assert_eq!(serde_json::to_value(&value.write_permission).unwrap()["state"],state);
            assert_eq!(client.requests.lock().len(),if state=="allowed" {3} else {2},"Only a candidate grant adds an exact-parent GET.");
        }
    }
    #[tokio::test]
    async fn hierarchy_github_public_scope_private_missing_and_conflicting_metadata_fail_closed() {
        for (field,replacement,state) in [
            ("private",serde_json::json!(true),"denied"),("private",Value::Null,"unknown"),("visibility",Value::Null,"unknown"),
            ("archived",serde_json::json!(true),"denied"),("archived",Value::Null,"unknown"),
            ("permissions",serde_json::json!({"triage":false,"push":false,"maintain":false,"admin":false}),"denied"),
            ("permissions",serde_json::json!({"triage":"true","push":true}),"unknown"),
            ("permissions",serde_json::json!({}),"unknown"),
        ] {
            let mut repo=github_permission_repository(&["public_repo"]).unwrap();let mut value:Value=repo.json().unwrap();value[field]=replacement;repo.body=crate::transport::ApiBody::Bytes(serde_json::to_vec(&value).unwrap());
            let (client,context)=fixture(ForgeKind::Github,vec![Ok(repo),response(serde_json::json!([issue_body(ForgeKind::Github)]),None)]);let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
            assert_eq!(value.permission,ForgeAccountPermission::Allowed);assert_eq!(value.page.items.len(),1);assert_eq!(serde_json::to_value(value.write_permission).unwrap()["state"],state);
            assert_eq!(client.requests.lock().len(),2,"A missing or conflicting grant never triggers the parent permission GET.");
        }
    }
    #[tokio::test]
    async fn hierarchy_github_grant_never_authorizes_another_parent_repository_or_pull_request() {
        for (field,value) in [("id",serde_json::json!(92)),("node_id",serde_json::json!("I_other")),("number",serde_json::json!(8)),("repository_url",serde_json::json!("https://forge.fixture.invalid/api/v3/repos/other/repo")),("pull_request",serde_json::json!({"url":"native-pull"}))] {
            let mut parent=issue_body(ForgeKind::Github);parent[field]=value;
            let (client,context)=fixture(ForgeKind::Github,vec![github_permission_repository(&["repo"]),response(serde_json::json!([]),None),response(parent,None)]);let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            let result=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await;
            if matches!(field,"repository_url"|"pull_request") {
                let ForgeIssueData::Relations(value)=result.unwrap() else {panic!("relations")};assert!(matches!(value.write_permission,ForgeAccountPermission::Unknown {..}));
            } else {assert!(result.is_err(),"{field}");}
        }
    }

    #[tokio::test]
    async fn hierarchy_github_accepted_scope_requirements_are_not_authorized_grants() {
        let mut repo=github_permission_repository(&[]).unwrap();repo.headers.insert("x-accepted-oauth-scopes","repo".parse().unwrap());repo.headers.insert("x-accepted-github-permissions","issues=write".parse().unwrap());
        let (client,context)=fixture(ForgeKind::Github,vec![Ok(repo),response(serde_json::json!([issue_body(ForgeKind::Github)]),None)]);let handle=snapshot_handle(&client,&context,ForgeKind::Github);
        let ForgeIssueData::Relations(value)=read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.unwrap() else {panic!("relations")};
        assert_eq!(value.permission,ForgeAccountPermission::Allowed);assert!(matches!(value.write_permission,ForgeAccountPermission::Unknown {..}));assert_eq!(value.page.items.len(),1);assert_eq!(client.requests.lock().len(),2);
    }
    #[tokio::test]
    async fn hierarchy_read_rejects_changed_account_and_origin_before_permission_evidence() {
        for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
            for changed_account in [false,true] {
                let (client,context)=fixture(provider,vec![response(repository_body(provider),None)]);let mut handle=snapshot_handle(&client,&context,provider);
                if changed_account {handle.account=ForgeAccountId("019a12a0-0000-7000-8000-000000000099".into());} else {handle.origin=ForgeOriginId("https://other.fixture.invalid".into());}
                assert!(read(&client,&context,&ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Children,page:1},&CancellationToken::new()).await.is_err());
                assert_eq!(client.requests.lock().len(),1,"No parent or relation request under a mismatched native context.");
            }
        }
    }

    #[tokio::test]
    async fn task_snapshot_github_global_transfer_keeps_native_node_without_target_content() {
        let body=serde_json::json!({"data":{"node":{"id":"I_91","databaseId":91,"number":8,"url":"https://forge.fixture.invalid/team/moved/issues/8","repository":{"id":"R_18","databaseId":18}}}});
        let (client,context)=fixture(ForgeKind::Github,vec![response(body,None)]);
        let handle=snapshot_handle(&client,&context,ForgeKind::Github);
        let located=locate_issue(&client,&context,&handle,&CancellationToken::new()).await.unwrap();
        assert_eq!(located.handle.repository,StableRepositoryId::Github {repository_id:"18".into(),node_id:"R_18".into()});
        assert_eq!(located.handle.resource,ForgeResourceId::Github {id:"91".into(),node_id:Some("I_91".into()),number:Some("8".into())});
        assert!(located.observation.is_none());assert!(located.moved_from.is_none());
        assert_eq!(client.requests.lock().len(),1,"Target body must wait for server account re-admission");
    }
    #[tokio::test]
    async fn task_snapshot_gitlab_move_follows_only_explicit_native_moved_to_id() {
        let mut source=issue_body(ForgeKind::Gitlab);source["moved_to_id"]=99.into();
        let target=serde_json::json!({"data":{"issue":{"id":"gid://gitlab/Issue/99","iid":"8","webUrl":"https://forge.fixture.invalid/team/moved/-/issues/8","project":{"id":"gid://gitlab/Project/18"}}}});
        let (client,context)=fixture(ForgeKind::Gitlab,vec![response(repository_body(ForgeKind::Gitlab),None),response(source,None),response(target,None)]);
        let handle=snapshot_handle(&client,&context,ForgeKind::Gitlab);
        let located=locate_issue(&client,&context,&handle,&CancellationToken::new()).await.unwrap();
        assert_eq!(located.moved_from,Some(handle));assert!(located.observation.is_none());
        assert_eq!(located.handle.repository,StableRepositoryId::Gitlab {project_id:"18".into()});
        assert_eq!(located.handle.resource,ForgeResourceId::Gitlab {id:"99".into(),number:Some("8".into())});
        assert_eq!(client.requests.lock().len(),3,"Global location is metadata only; no target body yet");
    }
    #[tokio::test]
    async fn task_snapshot_location_rejects_wrong_node_origin_missing_and_permission() {
        for body in [
            serde_json::json!({"data":{"node":null}}),
            serde_json::json!({"data":{"node":{"id":"different","databaseId":91,"number":8,"url":"https://forge.fixture.invalid/team/moved/issues/8","repository":{"id":"R_18","databaseId":18}}}}),
            serde_json::json!({"data":{"node":{"id":"I_91","databaseId":92,"number":8,"url":"https://forge.fixture.invalid/team/moved/issues/8","repository":{"id":"R_18","databaseId":18}}}}),
            serde_json::json!({"data":{"node":{"id":"I_91","databaseId":91,"number":8,"url":"https://other.fixture.invalid/team/moved/issues/8","repository":{"id":"R_18","databaseId":18}}}}),
        ] {
            let (client,context)=fixture(ForgeKind::Github,vec![response(body,None)]);
            let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            assert!(locate_issue(&client,&context,&handle,&CancellationToken::new()).await.is_err());
        }
        for error in [ForgeError::Auth("fixture denied".into()),ForgeError::PermissionDenied("fixture denied".into()),ForgeError::Unsupported("global query absent".into())] {
            let (client,context)=fixture(ForgeKind::Github,vec![Err(error.clone())]);
            let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            assert_eq!(locate_issue(&client,&context,&handle,&CancellationToken::new()).await.err(),Some(error));
        }
    }
    #[tokio::test]
    async fn task_snapshot_global_location_never_accepts_partial_graphql_data() {
        let node=serde_json::json!({"id":"I_91","databaseId":91,"number":8,"url":"https://forge.fixture.invalid/team/moved/issues/8","repository":{"id":"R_18","databaseId":18}});
        for (code,denied) in [("FORBIDDEN",true),("UNAUTHORIZED",true),("INTERNAL",false),("undefinedField",false)] {
            let body=serde_json::json!({"data":{"node":node},"errors":[{"extensions":{"code":code},"message":"private error text"}]});
            let (client,context)=fixture(ForgeKind::Github,vec![response(body,None)]);let handle=snapshot_handle(&client,&context,ForgeKind::Github);
            let error=locate_issue(&client,&context,&handle,&CancellationToken::new()).await.err().expect("Partial GraphQL must fail");
            assert_eq!(matches!(error,ForgeError::PermissionDenied(_)),denied);assert!(!error.to_string().contains("private error text"));
        }
    }
}
