//! GitHub issue type, hierarchy, dependency and project membership writes.
//! Each proposal produces one native mutation; reads and reconciliation never resend.
use noli_ui_api::*;
use serde_json::{Value,json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError,transport::{ApiRequest,ForgeRequester},resources::validate_handle};
type Result<T,E=ForgeError> = std::result::Result<T,E>;
fn input(message:&str)->ForgeError {ForgeError::Input(message.into())}
fn conflict(message:&str)->ForgeError {ForgeError::Conflict(message.into())}
fn text<'a>(value:&'a Value,key:&str)->Result<&'a str> {value[key].as_str().ok_or_else(||input("Missing GitHub issue metadata."))}
fn node_id(handle:&ForgeResourceHandle)->Result<&str> {
    if handle.kind!=ForgeResourceKind::Issue {return Err(input("Select a GitHub issue."));}
    match &handle.resource {ForgeResourceId::Github {node_id:Some(id),..} if !id.is_empty()=>Ok(id),_=>Err(input("A native GitHub issue node ID is required."))}
}
fn validate(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle)->Result<()> {
    if client.origin().provider!=ForgeKind::Github {return Err(ForgeError::Unsupported("GitHub issue fields are not GitLab issue fields.".into()));}
    if handle.origin!=context.repository.origin || handle.account!=context.account || handle.repository.provider()!=ForgeKind::Github {return Err(input("Related issue belongs to another origin or acting account."));}
    let mut related=context.clone();related.repository.id=handle.repository.clone();
    validate_handle(client.origin(),&related,handle)?;
    node_id(handle)?;Ok(())
}
async fn query(client:&(impl ForgeRequester+?Sized),document:&str,variables:Value,cancel:&CancellationToken)->Result<Value> {
    let value:Value=client.request(ApiRequest::graphql_query(document,variables,1)?,cancel).await?.json()?;
    if value.get("errors").is_some_and(|errors| !errors.is_null() && errors.as_array().is_none_or(|errors| !errors.is_empty())) || !value["data"].is_object() {return Err(input("GitHub field observation is incomplete or contains errors."));}
    Ok(value)
}
async fn observe(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle,fields:&str,cancel:&CancellationToken)->Result<Value> {
    validate(client,context,handle)?;
    let document=format!("query NoliGithubIssueFields($id:ID!) {{ node(id:$id) {{ __typename ... on Issue {{ id databaseId updatedAt viewerCanUpdate repository {{ databaseId }} {fields} }} }} }}");
    let mut body=query(client,&document,json!({"id":node_id(handle)?}),cancel).await?;
    let value=body["data"]["node"].take();
    let ForgeResourceId::Github {id,..}=&handle.resource else {return Err(input("GitHub issue identity required."));};
    if value["__typename"]!="Issue" || text(&value,"id")?!=node_id(handle)? || value["databaseId"].as_u64()!=id.parse::<u64>().ok() || value["repository"]["databaseId"].as_u64()!=handle.repository.provider_id().parse::<u64>().ok() {return Err(conflict("GitHub issue identity changed."));}
    Ok(value)
}
fn permission(value:&Value)->Result<()> {
    if value["viewerCanUpdate"].as_bool()!=Some(true) {return Err(ForgeError::PermissionDenied("The acting account cannot update this GitHub issue.".into()));}Ok(())
}
async fn collection(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle,field:&str,cancel:&CancellationToken)->Result<Vec<Value>> {
    let mut cursor:Option<String>=None;
    let mut result=Vec::new();
    for _ in 0..100 {
        let selection=if field=="projectItems" {"id project { id }"} else {"id"};
        let document=format!("query NoliGithubIssueCollection($id:ID!,$after:String) {{ node(id:$id) {{ __typename ... on Issue {{ id {field}(first:100,after:$after) {{ nodes {{ {selection} }} pageInfo {{ hasNextPage endCursor }} }} }} }} }}");
        let body=query(client,&document,json!({"id":node_id(handle)?,"after":cursor}),cancel).await?;
        let value=&body["data"]["node"];
        if value["__typename"]!="Issue" || text(value,"id")?!=node_id(handle)? {return Err(conflict("GitHub relationship owner changed."));}
        let connection=&value[field];
        let nodes=connection["nodes"].as_array().ok_or_else(||input("Incomplete GitHub relationship collection."))?;
        if nodes.len()>100 || result.len()+nodes.len()>10000 {return Err(input("GitHub relationship collection exceeds its bound."));}
        for node in nodes {text(node,"id")?;if field=="projectItems" {text(&node["project"],"id")?;}result.push(node.clone());}
        match connection["pageInfo"]["hasNextPage"].as_bool() {
            Some(false)=>return Ok(result),
            Some(true)=>{let next=text(&connection["pageInfo"],"endCursor")?;if next.is_empty() || cursor.as_deref()==Some(next) {return Err(input("GitHub relationship cursor did not advance."));}cursor=Some(next.into());},
            None=>return Err(input("Missing GitHub relationship page information.")),
        }
    }
    let _=context;
    Err(input("GitHub relationship collection was truncated."))
}
fn native_parent(value:&Value)->Result<Option<&str>> {if value["parent"].is_null() {Ok(None)} else {text(&value["parent"],"id").map(Some)}}
fn contains(values:&[Value],id:&str)->bool {values.iter().any(|value|value["id"].as_str()==Some(id))}
fn mutation(name:&str,input_type:&str,fields:Value)->Result<ApiRequest> {
    ApiRequest::graphql_mutation(&format!("mutation NoliGithubIssueChange($input:{input_type}!) {{ {name}(input:$input) {{ __typename }} }}"),json!({"input":fields}),1)
}
async fn available_types(client:&(impl ForgeRequester+?Sized),handle:&ForgeResourceHandle,cancel:&CancellationToken)->Result<Vec<ForgeGithubIssueType>> {
    let StableRepositoryId::Github {node_id:repository,..}=&handle.repository else {return Err(input("GitHub repository required."));};
    let mut cursor:Option<String>=None;let mut available_types=Vec::new();
    for _ in 0..20 {
        let body=query(client,"query NoliGithubIssueTypes($id:ID!,$after:String) { node(id:$id) { ... on Repository { id issueTypes(first:100,after:$after) { nodes { id name } pageInfo {hasNextPage endCursor} } } } }",json!({"id":repository,"after":cursor}),cancel).await?;
        let repository_value=&body["data"]["node"];
        if text(repository_value,"id")?!=repository {return Err(conflict("GitHub repository issue types changed identity."));}
        let types=&repository_value["issueTypes"];
        let nodes=types["nodes"].as_array().ok_or_else(||input("Missing GitHub repository issue types."))?;
        if nodes.len()>100 {return Err(input("GitHub issue types exceed page bound."));}
        for item in nodes {available_types.push(ForgeGithubIssueType {id:text(item,"id")?.into(),name:text(item,"name")?.into()});}
        match types["pageInfo"]["hasNextPage"].as_bool() {
            Some(false)=>return Ok(available_types),
            Some(true)=>{let next=text(&types["pageInfo"],"endCursor")?;if next.is_empty() || cursor.as_deref()==Some(next) {return Err(input("GitHub issue type cursor did not advance."));}cursor=Some(next.into());},
            None=>return Err(input("Missing GitHub issue type page information.")),
        }
    }
    Err(input("GitHub issue types were truncated."))
}
pub async fn metadata(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle,cancel:&CancellationToken)->Result<ForgeGithubIssueMetadata> {
    let value=observe(client,context,handle,"issueType { id } parent { id }",cancel).await?;
    Ok(ForgeGithubIssueMetadata {handle:handle.clone(),issue_type:if value["issueType"].is_null() {None} else {Some(text(&value["issueType"],"id")?.into())},parent:native_parent(&value)?.map(Into::into),available_types:available_types(client,handle,cancel).await?})
}
pub async fn prepare(client:&(impl ForgeRequester+?Sized),op:&ForgeMutationIdentity,change:&ForgeGithubIssueMutation,cancel:&CancellationToken)->Result<ApiRequest> {
    change.validate().map_err(input)?;
    let value=observe(client,&op.context,&op.target,"issueType { id } parent { id }",cancel).await?;
    permission(&value)?;
    if !matches!(&op.precondition,ForgeMutationPrecondition::UpdatedAt {value:expected} if text(&value,"updatedAt").is_ok_and(|actual|actual==expected)) {return Err(conflict("GitHub issue changed before its field mutation."));}
    let id=node_id(&op.target)?;
    use ForgeGithubIssueMutation::*;
    match change {
        IssueType {issue_type,expected_type}=>{
            let observed=if value["issueType"].is_null() {None} else {Some(text(&value["issueType"],"id")?)};
            if observed!=expected_type.as_deref() {return Err(conflict("Issue type changed. Review again."));}
            if let Some(desired)=issue_type {
                if !available_types(client,&op.target,cancel).await?.iter().any(|item|item.id==*desired) {return Err(input("Issue type is not available in this repository."));}
            }
            mutation("updateIssueIssueType","UpdateIssueIssueTypeInput",json!({"issueId":id,"issueTypeId":issue_type}))
        },
        Parent {parent,expected_parent}=>{
            for handle in parent.iter().chain(expected_parent.iter()) {validate(client,&op.context,handle)?;if handle.same_resource(&op.target) {return Err(input("An issue cannot parent itself."));}}
            if native_parent(&value)?!=expected_parent.as_ref().map(node_id).transpose()? {return Err(conflict("Issue parent changed. Review again."));}
            if let Some(parent)=parent {permission(&observe(client,&op.context,parent,"",cancel).await?)?;mutation("addSubIssue","AddSubIssueInput",json!({"issueId":node_id(parent)?,"subIssueId":id,"replaceParent":true}))}
            else if let Some(parent)=expected_parent {permission(&observe(client,&op.context,parent,"",cancel).await?)?;mutation("removeSubIssue","RemoveSubIssueInput",json!({"issueId":node_id(parent)?,"subIssueId":id}))}
            else {Err(input("Issue has no parent to remove."))}
        },
        SubIssue {child,present,expected_present}=>{
            validate(client,&op.context,child)?;if child.same_resource(&op.target) {return Err(input("An issue cannot be its own sub-issue."));}
            observe(client,&op.context,child,"",cancel).await?;
            if contains(&collection(client,&op.context,&op.target,"subIssues",cancel).await?,node_id(child)?)!=*expected_present {return Err(conflict("Sub-issue membership changed."));}
            if *present {mutation("addSubIssue","AddSubIssueInput",json!({"issueId":id,"subIssueId":node_id(child)?,"replaceParent":false}))}
            else {mutation("removeSubIssue","RemoveSubIssueInput",json!({"issueId":id,"subIssueId":node_id(child)?}))}
        },
        Dependency {issue,direction,present,expected_present}=>{
            validate(client,&op.context,issue)?;if issue.same_resource(&op.target) {return Err(input("An issue cannot depend on itself."));}
            let peer=observe(client,&op.context,issue,"",cancel).await?;
            let field=match direction {ForgeGithubDependencyDirection::BlockedBy=>"blockedBy",ForgeGithubDependencyDirection::Blocking=>"blocking"};
            if contains(&collection(client,&op.context,&op.target,field,cancel).await?,node_id(issue)?)!=*expected_present {return Err(conflict("Issue dependency changed."));}
            let (blocked,blocker)=match direction {ForgeGithubDependencyDirection::BlockedBy=>(id,node_id(issue)?),ForgeGithubDependencyDirection::Blocking=>{permission(&peer)?;(node_id(issue)?,id)}};
            mutation(if *present {"addBlockedBy"} else {"removeBlockedBy"},if *present {"AddBlockedByInput"} else {"RemoveBlockedByInput"},json!({"issueId":blocked,"blockingIssueId":blocker}))
        },
        Project {project_id,present,expected_present}=>{
            let body=query(client,"query NoliGithubIssueProject($id:ID!) { node(id:$id) { __typename ... on ProjectV2 { id viewerCanUpdate } } }",json!({"id":project_id}),cancel).await?;
            let project=&body["data"]["node"];if project["__typename"]!="ProjectV2" || text(project,"id")?!=project_id {return Err(input("Select an accessible GitHub ProjectV2."));}permission(project)?;
            let items=collection(client,&op.context,&op.target,"projectItems",cancel).await?;
            let mut matched=items.iter().filter(|item|item["project"]["id"].as_str()==Some(project_id));
            let item=matched.next();if matched.next().is_some() {return Err(conflict("Project membership is ambiguous."));}
            if item.is_some()!=*expected_present {return Err(conflict("Issue project membership changed."));}
            if *present {mutation("addProjectV2ItemById","AddProjectV2ItemByIdInput",json!({"projectId":project_id,"contentId":id}))}
            else {mutation("deleteProjectV2Item","DeleteProjectV2ItemInput",json!({"projectId":project_id,"itemId":text(item.ok_or_else(||input("Issue is not in that project."))?,"id")?}))}
        },
    }
}
pub async fn reconcile(client:&(impl ForgeRequester+?Sized),op:&ForgeMutationIdentity,change:&ForgeGithubIssueMutation,cancel:&CancellationToken)->Result<bool> {
    let value=observe(client,&op.context,&op.target,"issueType { id } parent { id }",cancel).await?;
    use ForgeGithubIssueMutation::*;
    Ok(match change {
        IssueType {issue_type,..}=>if value["issueType"].is_null() {issue_type.is_none()} else {Some(text(&value["issueType"],"id")?)==issue_type.as_deref()},
        Parent {parent,..}=>native_parent(&value)?==parent.as_ref().map(node_id).transpose()?,
        SubIssue {child,present,..}=>contains(&collection(client,&op.context,&op.target,"subIssues",cancel).await?,node_id(child)?)==*present,
        Dependency {issue,direction,present,..}=>contains(&collection(client,&op.context,&op.target,match direction {ForgeGithubDependencyDirection::BlockedBy=>"blockedBy",ForgeGithubDependencyDirection::Blocking=>"blocking"},cancel).await?,node_id(issue)?)==*present,
        Project {project_id,present,..}=>collection(client,&op.context,&op.target,"projectItems",cancel).await?.iter().any(|item|item["project"]["id"].as_str()==Some(project_id))==*present,
    })
}
