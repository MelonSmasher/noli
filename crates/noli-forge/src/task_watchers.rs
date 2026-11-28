//! Native issue and CI observations. Text is hashed, never copied into wake events.
use noli_ui_api::*;
use serde::Serialize;
use sha2::{Digest,Sha256};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError,forge_issues,transport::{ApiRequest,ForgeRequester}};

#[derive(Clone)]
pub struct WatchObservation {
    pub facts:Vec<WatchFact>,
    pub terminal:bool,
    pub issue:Option<ForgeIssue>,
}
fn failed(message:&str)->ForgeError {ForgeError::Failed(message.into())}
pub fn fact<T:Serialize>(key:&str,value:&T,class:EventClass,role:AuthorRole,actionable:bool,count:u32)->Result<WatchFact,ForgeError> {
    let body=serde_json::to_vec(value).map_err(|_|failed("Watch state cannot be encoded."))?;
    Ok(WatchFact {key:format!("{:x}",Sha256::digest(key.as_bytes())),digest:format!("{:x}",Sha256::digest(&body)),class,role,count:count.max(1),actionable})
}

pub async fn issue(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle,allowlist:&[String],cancel:&CancellationToken)->Result<WatchObservation,ForgeError> {
    let ForgeIssueData::Detail(issue)=forge_issues::read(client,context,&ForgeIssueRead::Detail {handle:handle.clone()},cancel).await? else {return Err(failed("Issue detail observation is missing."))};
    let mut assignees=issue.assignees.iter().map(|user|user.id.as_str()).collect::<Vec<_>>();assignees.sort_unstable();
    let mut labels=issue.labels.iter().map(String::as_str).collect::<Vec<_>>();labels.sort_unstable();
    let mut facts=vec![
        fact("state",&issue.state,EventClass::IssueState,AuthorRole::System,true,1)?,
        fact("assignees",&assignees,EventClass::IssueAssignment,AuthorRole::System,true,assignees.len() as u32)?,
        fact("labels",&labels,EventClass::IssueLabels,AuthorRole::System,true,labels.len() as u32)?,
        fact("milestone",&issue.milestone.as_ref().map(|m|m.id.as_str()),EventClass::IssueMilestone,AuthorRole::System,true,1)?,
        fact("content",&(&issue.title,&issue.body),EventClass::IssueContent,AuthorRole::System,true,1)?,
    ];
    facts.extend(issue_events(client,context,handle,allowlist,cancel).await?.facts);
    Ok(WatchObservation {facts,terminal:false,issue:Some(issue)})
}

pub async fn issue_events(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle,allowlist:&[String],cancel:&CancellationToken)->Result<WatchObservation,ForgeError> {
    let mut facts=Vec::new();
    let mut authors=std::collections::HashMap::<String,(Option<String>,AuthorRole)>::new();
    let github=context.repository.id.provider()==ForgeKind::Github;
    // Never publish an incomplete frontier. The page bound is the existing issue browser bound.
    for page in 1..=20 {
        let ForgeIssueData::Timeline(entries)=forge_issues::read(client,context,&ForgeIssueRead::Timeline {handle:handle.clone(),stream:ForgeIssueTimelineStream::Discussion,page},cancel).await? else {return Err(failed("Issue timeline observation is missing."))};
        if entries.truncated || (page==20 && entries.next_page.is_some()) {return Err(failed("Issue watch timeline exceeds its bounded frontier."));}
        for entry in entries.items {
            if entry.event!="commented" {continue;}
            let role=if let Some(author)=entry.author {
                if let Some((login,role))=authors.get(&author.id) {
                    if github && login.as_deref()!=Some(author.login.as_str()) {return Err(failed("Native author login changed during observation."));}
                    *role
                } else {
                    let role=if allowlist.iter().any(|id|id==&author.id) {AuthorRole::Allowlisted}
                        else {verified_writer(client,context,&author,cancel).await?};
                    let login=if github {Some(author.login)}else{None};
                    authors.insert(author.id,(login,role));
                    role
                }
            } else {AuthorRole::Unknown};
            facts.push(fact(&format!("comment:{}",entry.id),&(&entry.id,&entry.body),EventClass::Comment,role,true,1)?);
        }
        if entries.next_page.is_none() {break;}
    }
    Ok(WatchObservation {facts,terminal:false,issue:None})
}

/// Read native blocking relations; lack of support/permission is not an empty graph.
pub async fn issue_dependency_links(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle,cancel:&CancellationToken)->Result<(ForgeFeatureSupport,ForgeAccountPermission,std::collections::BTreeMap<String,ForgeResourceHandle>),ForgeError> {
    let mut authority=None;
    let mut targets=std::collections::BTreeMap::new();
    for page in 1..=FORGE_ISSUE_MAX_PAGES {
        let read=ForgeIssueRead::Relations {handle:handle.clone(),kind:ForgeIssueRelationKind::BlockedBy,page};
        let data=forge_issues::read(client,context,&read,cancel).await?;
        forge_issues::validate_data(context,&read,&data)?;
        let ForgeIssueData::Relations(relations)=data else {return Err(failed("Dependency observation returned another resource."))};
        if relations.page.truncated || (page==FORGE_ISSUE_MAX_PAGES && relations.page.next_page.is_some()) {return Err(failed("Dependency graph exceeds its bounded frontier."));}
        let current=(relations.support,relations.permission);
        if let Some(expected)=&authority {
            if expected!=&current {return Err(failed("Dependency capability changed during pagination."));}
        } else {authority=Some(current.clone());}
        for relation in relations.page.items {
            let key=serde_json::to_string(&(&relation.target.repository,&relation.target.resource)).map_err(|_|failed("Dependency identity cannot be encoded."))?;
            if targets.insert(key,relation.target).is_some() {return Err(failed("Dependency graph repeats a native resource."));}
        }
        if relations.page.next_page.is_none() {
            return Ok((current.0,current.1,targets));
        }
    }
    Err(failed("Dependency graph exceeds its bounded frontier."))
}

/// Association labels do not prove write permission. Query repository permission for this identity.
pub async fn verified_writer(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,author:&ForgeUser,cancel:&CancellationToken)->Result<AuthorRole,ForgeError> {
    let encode=|value:&str|percent_encoding::utf8_percent_encode(value,percent_encoding::NON_ALPHANUMERIC).to_string();
    let path=match &context.repository.id {
        StableRepositoryId::Gitlab {project_id}=>format!("projects/{project_id}/members/all/{}",encode(&author.id)),
        StableRepositoryId::Github {..}=>{
            let repo=crate::origins::resolve_repository(client,crate::origins::RepositorySelector::Stable(context.repository.id.clone()),cancel).await?;
            if repo.repository.repository!=context.repository {return Err(failed("Issue author repository changed."));}
            let (owner,name)=repo.repository.path.split_once('/').filter(|(_,name)|!name.contains('/')).ok_or_else(||failed("Invalid native repository path."))?;
            format!("repos/{}/{}/collaborators/{}/permission",encode(owner),encode(name),encode(&author.login))
        }
    };
    let response=match client.request(ApiRequest::get(path),cancel).await {
        Ok(response)=>response,
        Err(ForgeError::NotFound(_)|ForgeError::PermissionDenied(_)|ForgeError::Unsupported(_))=>return Ok(AuthorRole::Unknown),
        Err(error)=>return Err(error),
    };
    if response.status!=200 {return Err(failed("Writer permission requires a complete response."));}
    let body:serde_json::Value=response.json()?;
    let allowed=match context.repository.id.provider() {
        ForgeKind::Gitlab=>body["id"].as_u64().map(|id|id.to_string()).as_deref()==Some(author.id.as_str()) && body["access_level"].as_u64().is_some_and(|level|level>=30),
        ForgeKind::Github=>body["user"]["id"].as_u64().map(|id|id.to_string()).as_deref()==Some(author.id.as_str()) && matches!(body["permission"].as_str(),Some("write"|"maintain"|"admin")),
    };
    Ok(if allowed {AuthorRole::VerifiedWriter}else{AuthorRole::Unknown})
}

pub async fn ci(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle,cancel:&CancellationToken)->Result<WatchObservation,ForgeError> {
    let request=ForgeCiRequest {selection:ForgeCiSelection {run:Some(handle.clone()),..Default::default()},include_retried:false,offline:false};
    let observation=crate::forge_ci::read(client,context,&request,cancel).await?;
    if !observation.complete {return Err(failed("CI watch requires a complete observation."));}
    let selected=observation.selected_run.as_ref().ok_or_else(||failed("Watched CI run is missing."))?;
    let facts=vec![fact("ci_state",&(&selected.status,&selected.conclusion,selected.attempt),EventClass::CiState,AuthorRole::System,matches!(selected.status.as_str(),"completed"|"failed"|"success"|"canceled"|"cancelled"|"manual"|"blocked")||selected.conclusion.is_some(),1)?];
    Ok(WatchObservation {facts,terminal:false,issue:None})
}

pub async fn backlog(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,query:&ForgeIssueQuery,cancel:&CancellationToken)->Result<WatchObservation,ForgeError> {
    query.validate().map_err(|message|ForgeError::Input(message.into()))?;
    let mut states=std::collections::BTreeMap::new();
    for page in 1..=20 {
        let ForgeIssueData::List(result)=forge_issues::read(client,context,&ForgeIssueRead::List {query:query.clone(),page},cancel).await? else {return Err(failed("Backlog observation is not a native issue list."));};
        if result.truncated || (page==20 && result.next_page.is_some()) {return Err(failed("Backlog exceeds the bounded watcher scope."));}
        for issue in result.items {
            let mut labels=issue.labels;labels.sort_unstable();
            let mut users=issue.assignees.into_iter().map(|user|user.id).collect::<Vec<_>>();users.sort_unstable();
            let key=serde_json::to_string(&issue.handle.resource).map_err(|_|failed("Native issue identity cannot be encoded."))?;
            states.insert(key,(issue.state,labels,users,issue.milestone.map(|milestone|milestone.id)));
        }
        if result.next_page.is_none() {break;}
    }
    let count=states.len() as u32;
    Ok(WatchObservation {facts:vec![fact("backlog",&states,EventClass::IssueState,AuthorRole::System,true,count)?],terminal:false,issue:None})
}

#[cfg(test)]
#[path = "task_watchers_tests.rs"]
mod tests;
