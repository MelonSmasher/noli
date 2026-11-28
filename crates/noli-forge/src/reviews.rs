//! Native review reads and single-send intents. Never invokes Git or provider CLIs.
mod writes;
mod lifecycle;
mod comments;
mod discovery;
pub use writes::{canonical_action, prepare, reconcile};
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use crate::{ForgeError, resources::{resource_handle, validate_handle}, transport::{ApiRequest, ForgeRequester, request_rest_page}};
type Result<T, E = ForgeError> = std::result::Result<T, E>;
fn bad(message: &str) -> ForgeError { ForgeError::Failed(message.into()) }
fn input(message: &str) -> ForgeError { ForgeError::Input(message.into()) }
fn conflict() -> ForgeError { ForgeError::Conflict("The review changed. Refresh its diff and prepare a new approval.".into()) }
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> { v[key].as_str().ok_or_else(|| bad("Review response omitted a required field.")) }
fn id(v: &Value, key: &str) -> Result<String> {
    let result = v[key].as_u64().map(|n| n.to_string()).or_else(|| v[key].as_str().map(str::to_owned)).ok_or_else(|| bad("Review identity is missing."))?;
    if result.is_empty() || result.starts_with('0') || result.len()>40 || !result.bytes().all(|b| b.is_ascii_digit()) { return Err(bad("Invalid native review identity.")); }
    Ok(result)
}
fn boolean(v: &Value, key: &str) -> Result<bool> { v[key].as_bool().ok_or_else(|| bad("Review permission or state is missing.")) }
fn enc(v: &str) -> String { percent_encoding::utf8_percent_encode(v,percent_encoding::NON_ALPHANUMERIC).to_string() }
fn valid_sha(v: &str) -> bool { matches!(v.len(),40|64) && v.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) }
fn user(v: &Value, github: bool) -> Result<ForgeUser> { Ok(ForgeUser { id:id(v,"id")?,login:text(v,if github {"login"} else {"username"})?.into(),display_name:v["name"].as_str().map(str::to_owned) }) }
async fn get(client: &(impl ForgeRequester+?Sized), path: String, cancel: &CancellationToken) -> Result<Value> {
    let mut request=ApiRequest::get(path); request.max_bytes=2*1024*1024;
    let response=client.request(request,cancel).await?;
    if response.status!=200 { return Err(bad("Review read requires a complete response.")); }
    response.json()
}
async fn graphql(client: &(impl ForgeRequester+?Sized), query: &str, variables: Value, cancel: &CancellationToken) -> Result<Value> {
    let mut request=ApiRequest::graphql_query(query,variables,100)?; request.max_bytes=4*1024*1024;
    let response=client.request(request,cancel).await?;
    let value:Value=response.json()?;
    if response.status!=200 || value.get("errors").is_some_and(|e| !e.is_null()) { return Err(bad("The provider could not return a complete review query.")); }
    Ok(value)
}
struct Target { api:String, number:String, value:Value, github:bool }
async fn target(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle,cancel:&CancellationToken)->Result<Target> {
    validate_handle(client.origin(),context,handle)?;
    if handle.kind!=ForgeResourceKind::Review { return Err(input("Select a pull or merge request.")); }
    let (native,number)=match &handle.resource {
        ForgeResourceId::Github{id,number:Some(number),..}|ForgeResourceId::Gitlab{id,number:Some(number)}=>(id,number),
        _=>return Err(input("Review has no native number.")),
    };
    let resolved=crate::origins::resolve_repository(client,crate::origins::RepositorySelector::Stable(context.repository.id.clone()),cancel).await?;
    if resolved.repository.repository!=context.repository { return Err(conflict()); }
    let github=client.origin().provider==ForgeKind::Github;
    let api=match &context.repository.id {
        StableRepositoryId::Github{..}=>{
            let (owner,name)=resolved.repository.path.split_once('/').filter(|(_,n)|!n.contains('/')).ok_or_else(||bad("Invalid repository path."))?;
            format!("repos/{}/{}/pulls/{number}",enc(owner),enc(name))
        },
        StableRepositoryId::Gitlab{project_id}=>format!("projects/{project_id}/merge_requests/{number}"),
    };
    let value=get(client,api.clone(),cancel).await?;
    if id(&value,"id")?!=*native || id(&value,if github {"number"}else{"iid"})?!=*number { return Err(conflict()); }
    if github {
        if id(&value["base"]["repo"],"id")?!=context.repository.id.provider_id() { return Err(conflict()); }
        if let ForgeResourceId::Github{node_id:Some(node),..}=&handle.resource { if text(&value,"node_id")?!=node {return Err(conflict());} }
    } else if id(&value,"target_project_id")?!=context.repository.id.provider_id() { return Err(conflict()); }
    Ok(Target {api,number:number.clone(),value,github})
}
fn revision(t:&Target)->Result<ForgeReviewRevision> {
    let (head,base,start)=if t.github {(text(&t.value["head"],"sha")?,text(&t.value["base"],"sha")?,None)} else {
        (text(&t.value["diff_refs"],"head_sha")?,text(&t.value["diff_refs"],"base_sha")?,Some(text(&t.value["diff_refs"],"start_sha")?.to_owned()))
    };
    let updated=text(&t.value,"updated_at")?;
    if !valid_sha(head)||!valid_sha(base)||start.as_deref().is_some_and(|s|!valid_sha(s))||crate::parse_time_ms(updated).is_none() {return Err(bad("Review has no stable diff revision yet."));}
    Ok(ForgeReviewRevision{head_sha:head.into(),base_sha:base.into(),start_sha:start,updated_at:updated.into()})
}
fn same_revision(left:&ForgeReviewRevision,right:&ForgeReviewRevision)->bool {
    left.head_sha==right.head_sha && left.base_sha==right.base_sha && left.start_sha==right.start_sha
}
async fn gitlab_can_update(client:&(impl ForgeRequester+?Sized),t:&Target,actor_id:&str,cancel:&CancellationToken)->Result<bool> {
    if id(&t.value["author"],"id")?==actor_id{return Ok(true);}
    let project=t.api.split("/merge_requests/").next().ok_or_else(||bad("Invalid review path."))?;
    let project=get(client,project.into(),cancel).await?;
    let permissions=&project["permissions"];
    let access=permissions["project_access"]["access_level"].as_u64().unwrap_or(0).max(permissions["group_access"]["access_level"].as_u64().unwrap_or(0));
    Ok(access>=30)
}
async fn detail(client:&(impl ForgeRequester+?Sized),handle:&ForgeResourceHandle,t:&Target,cancel:&CancellationToken)->Result<ForgeReviewDetail> {
    let actor=user(&get(client,"user".into(),cancel).await?,t.github)?;
    let author=&t.value[if t.github {"user"}else{"author"}];
    let authored=id(author,"id")?==actor.id;
    let open=text(&t.value,"state")?==if t.github {"open"}else{"opened"};
    let draft=boolean(&t.value,"draft")?;
    let mut approvals = None;
    let update=if t.github {
        let node=text(&t.value,"node_id")?;
        let result=graphql(client,"query($id:ID!){node(id:$id){... on PullRequest{id viewerCanUpdate reviewDecision}}}",json!({"id":node}),cancel).await?;
        if text(&result["data"]["node"],"id")?!=node {return Err(conflict());}
        approvals = Some(ForgeReviewApprovals { review_decision: result["data"]["node"]["reviewDecision"].as_str().map(str::to_owned), approvals_required: None, approvals_left: None, approved_by: vec![] });
        boolean(&result["data"]["node"],"viewerCanUpdate")?
    } else {
        gitlab_can_update(client,t,&actor.id,cancel).await?
    };
    let mut approve=None; let mut unapprove=None;
    if !t.github {
        match get(client,format!("{}/approvals",t.api),cancel).await {
            Ok(value)=>{
                approvals = Some(ForgeReviewApprovals {
                    review_decision: None,
                    approvals_required: value["approvals_required"].as_u64().and_then(|n| u32::try_from(n).ok()),
                    approvals_left: value["approvals_left"].as_u64().and_then(|n| u32::try_from(n).ok()),
                    approved_by: value["approved_by"].as_array().ok_or_else(|| bad("Approval users are missing."))?.iter().map(|entry| user(&entry["user"], false)).collect::<Result<Vec<_>>>()?,
                });
                approve=value["user_can_approve"].as_bool().map(|v|v&&open&&!draft);
                unapprove=value["user_has_approved"].as_bool().map(|v|v&&open);
            },
            Err(ForgeError::Unsupported(_)|ForgeError::NotFound(_)|ForgeError::PermissionDenied(_))=>{},
            Err(error)=>return Err(error),
        }
    }
    let reviewers=t.value[if t.github {"requested_reviewers"}else{"reviewers"}].as_array().ok_or_else(||bad("Reviewers are missing."))?.iter().map(|v|user(v,t.github)).collect::<Result<Vec<_>>>()?;
    let comment=!t.value[if t.github{"locked"}else{"discussion_locked"}].as_bool().unwrap_or(false)||update;
    Ok(ForgeReviewDetail {
        handle:handle.clone(),title:text(&t.value,"title")?.into(),
        body:t.value[if t.github{"body"}else{"description"}].as_str().unwrap_or("").into(),
        base_ref:if t.github{text(&t.value["base"],"ref")?}else{text(&t.value,"target_branch")?}.into(),
        head_ref:if t.github{text(&t.value["head"],"ref")?}else{text(&t.value,"source_branch")?}.into(),
        draft,open,actor,revision:revision(t)?,reviewers,approvals,
        permissions:ForgeReviewPermissions{update,request_reviewers:open&&update,comment,github_review:t.github&&open&&!draft&&!authored,gitlab_approve:approve,gitlab_unapprove:unapprove},
    })
}
fn comment(value:&Value,github:bool)->Result<ForgeReviewComment> {
    let author=&value["author"];
    let parsed=if author.is_null() || (github && author["databaseId"].is_null()){None}else if github {
        Some(ForgeUser{id:id(author,"databaseId")?,login:text(author,"login")?.into(),display_name:None})
    }else{Some(user(author,false)?)};
    Ok(ForgeReviewComment{id:if github{text(value,"id")?.into()}else{id(value,"id")?},body:text(value,"body")?.into(),author:parsed,created_at:text(value,if github{"createdAt"}else{"created_at"})?.into()})
}
const THREAD_FIELDS:&str="query($id:ID!,$after:String){node(id:$id){... on PullRequest{id reviewThreads(first:50,after:$after){nodes{id path line isOutdated isResolved viewerCanReply viewerCanResolve viewerCanUnresolve comments(first:100){nodes{id databaseId body createdAt author{login ... on User{databaseId} ... on Bot{databaseId}}} pageInfo{hasNextPage}}} pageInfo{hasNextPage endCursor}}}}}";
async fn threads(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,handle:&ForgeResourceHandle,t:&Target,page:u32,cursor:Option<&str>,cancel:&CancellationToken)->Result<ForgeReviewPage<ForgeReviewThread>> {
    if !(1..=20).contains(&page)||cursor.is_some_and(|v|v.is_empty()||v.len()>4096) {return Err(input("Review page is outside its bounded range."));}
    if t.github {
        if (page==1)!=cursor.is_none() {return Err(input("Review thread page and cursor disagree."));}
        let node=text(&t.value,"node_id")?;
        let value=graphql(client,THREAD_FIELDS,json!({"id":node,"after":cursor}),cancel).await?;
        if text(&value["data"]["node"],"id")?!=node {return Err(conflict());}
        let connection=&value["data"]["node"]["reviewThreads"];
        let items=connection["nodes"].as_array().ok_or_else(||bad("Review threads are missing."))?.iter().map(|v|{
            let comments=v["comments"]["nodes"].as_array().ok_or_else(||bad("Review comments are missing."))?.iter().map(|c|comment(c,true)).collect::<Result<Vec<_>>>()?;
            Ok(ForgeReviewThread{handle:resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::ReviewThread,ForgeResourceId::GithubNode{node_id:text(v,"id")?.into()},handle.web_url.clone())?,path:v["path"].as_str().map(str::to_owned),line:v["line"].as_u64().and_then(|v|u32::try_from(v).ok()),outdated:boolean(v,"isOutdated")?,resolved:boolean(v,"isResolved")?,can_reply:boolean(v,"viewerCanReply")?,can_resolve:boolean(v,"viewerCanResolve")?,can_unresolve:boolean(v,"viewerCanUnresolve")?,comments,comments_truncated:boolean(&v["comments"]["pageInfo"],"hasNextPage")?})
        }).collect::<Result<Vec<_>>>()?;
        let more=boolean(&connection["pageInfo"],"hasNextPage")?;
        let next=if more&&page<20{Some(text(&connection["pageInfo"],"endCursor")?.to_owned())}else{None};
        Ok(ForgeReviewPage{items,next_page:next.as_ref().map(|_|page+1),next_cursor:next,truncated:more&&page==20})
    }else{
        if cursor.is_some(){return Err(input("GitLab discussions use page numbers."));}
        let result=request_rest_page::<Value>(client,ApiRequest::get(format!("{}/discussions",t.api)),"",page,50,cancel).await?;
        let actor=user(&get(client,"user".into(),cancel).await?,false)?;
        let permission=gitlab_can_update(client,t,&actor.id,cancel).await?;
        let items=result.items.iter().map(|v|{
            let notes=v["notes"].as_array().filter(|v|!v.is_empty()).ok_or_else(||bad("Discussion notes are missing."))?;
            let first=&notes[0];
            let resolvable=first["resolvable"].as_bool().unwrap_or(false);
            let resolved=first["resolved"].as_bool().unwrap_or(false);
            Ok(ForgeReviewThread {
                handle:resource_handle(client.origin(),&context.account,&context.repository.id,ForgeResourceKind::ReviewThread,ForgeResourceId::GitlabDiscussion{discussion_id:text(v,"id")?.into()},handle.web_url.clone())?,
                path:first["position"]["new_path"].as_str().map(str::to_owned),
                line:first["position"]["new_line"].as_u64().and_then(|v|u32::try_from(v).ok()),
                outdated:first["position"]["head_sha"].as_str().is_some_and(|s|t.value["diff_refs"]["head_sha"].as_str()!=Some(s)),
                resolved,can_reply:(!t.value["discussion_locked"].as_bool().unwrap_or(false)||permission)&&!first["system"].as_bool().unwrap_or(true),
                can_resolve:resolvable&&permission&&!resolved,can_unresolve:resolvable&&permission&&resolved,
                comments:notes.iter().map(|c|comment(c,false)).collect::<Result<Vec<_>>>()?,comments_truncated:false,
            })
        }).collect::<Result<Vec<_>>>()?;
        Ok(ForgeReviewPage{items,next_page:result.next_page,next_cursor:None,truncated:result.truncated})
    }
}
/// Only file reads depend on the displayed diff. Feedback reads use native parent identity.
pub async fn read(client:&(impl ForgeRequester+?Sized),context:&ForgeCacheContext,read:&ForgeReviewRead,cancel:&CancellationToken)->Result<ForgeReviewData> {
    if let ForgeReviewRead::Discover{query}=read {
        return Ok(ForgeReviewData::Discovery(discovery::read(client,context,query,cancel).await?));
    }
    let handle=read.handle().ok_or_else(||input("Select a review."))?;
    let t=target(client,context,handle,cancel).await?;
    let data=match read {
        ForgeReviewRead::Detail{..}=>ForgeReviewData::Detail(detail(client,handle,&t,cancel).await?),
        ForgeReviewRead::Files{revision:expected,page,..}=>{
            if !same_revision(&revision(&t)?,expected){return Err(conflict());}
            let suffix=if t.github{"files"}else{"diffs"};
            let result=request_rest_page::<Value>(client,ApiRequest::get(format!("{}/{suffix}",t.api)),"",*page,50,cancel).await?;
            let items=result.items.iter().map(|v|{
                let path=text(v,if t.github{"filename"}else{"new_path"})?;
                let patch=v[if t.github{"patch"}else{"diff"}].as_str().map(str::to_owned);
                Ok(ForgeReviewFile{new_path:path.into(),old_path:v[if t.github{"previous_filename"}else{"old_path"}].as_str().unwrap_or(path).into(),unavailable:patch.is_none()||v["too_large"].as_bool().unwrap_or(false)||v["collapsed"].as_bool().unwrap_or(false),patch,status:if t.github{text(v,"status")?.into()}else if v["new_file"].as_bool()==Some(true){"added".into()}else if v["deleted_file"].as_bool()==Some(true){"removed".into()}else if v["renamed_file"].as_bool()==Some(true){"renamed".into()}else{"modified".into()}})
            }).collect::<Result<Vec<_>>>()?;
            ForgeReviewData::Files(ForgeReviewPage{items,next_page:result.next_page,next_cursor:None,truncated:result.truncated})
        },
        ForgeReviewRead::Threads{page,cursor,..}=>{
            ForgeReviewData::Threads(threads(client,context,handle,&t,*page,cursor.as_deref(),cancel).await?)
        },
        ForgeReviewRead::Comments{read,..}=>{
            ForgeReviewData::Comments(comments::read(client,&t,read,cancel).await?)
        },
        ForgeReviewRead::Lifecycle{..}=>{
            ForgeReviewData::Lifecycle(lifecycle::read(client,context,handle,&t,cancel).await?)
        },
        ForgeReviewRead::Discover{..}=>unreachable!("discovery is handled before resolving a review"),
    };
    if matches!(read,ForgeReviewRead::Files{..}) && !same_revision(&revision(&target(client,context,handle,cancel).await?)?,&revision(&t)?) {return Err(conflict());}
    Ok(data)
}
pub fn validate_data(context:&ForgeCacheContext,read:&ForgeReviewRead,data:&ForgeReviewData)->Result<()> {
    if let Some(handle)=read.handle() { handle.validate_for(context).map_err(input)?; }
    match (read,data) {
        (ForgeReviewRead::Detail{handle},ForgeReviewData::Detail(detail)) if detail.handle.same_resource(handle)=>detail.handle.validate_for(context).map_err(input),
        (ForgeReviewRead::Files{..},ForgeReviewData::Files(_))=>Ok(()),
        (ForgeReviewRead::Threads{..},ForgeReviewData::Threads(page))=>{
            for thread in &page.items {thread.handle.validate_for(context).map_err(input)?;if thread.handle.kind!=ForgeResourceKind::ReviewThread{return Err(input("Invalid review thread kind."));}}
            Ok(())
        },
        (ForgeReviewRead::Discover{query},ForgeReviewData::Discovery(data))=>discovery::validate_data(context,query,data),
        (ForgeReviewRead::Comments{read,..},ForgeReviewData::Comments(data))=>comments::validate_data(read,data),
        (ForgeReviewRead::Lifecycle{..},ForgeReviewData::Lifecycle(data))=>{
            let mut seen=std::collections::HashSet::new();
            if data.pending_todo_ids.len()>1000 || data.pending_todo_ids.iter().any(|id| id.parse::<u64>().ok().is_none_or(|n|n==0||n.to_string()!=*id)||!seen.insert(id)) {
                return Err(input("Invalid pending todo identities."));
            }
            if context.repository.id.provider()==ForgeKind::Github && !data.pending_todo_ids.is_empty(){return Err(input("GitHub has no native todo IDs."));}
            Ok(())
        },
        _=>Err(input("Review cache contains a different observation.")),
    }
}
