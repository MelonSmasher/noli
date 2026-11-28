use super::*;
use crate::{mutations::{marker, Reconciliation}, transport::{MutationMethod, PageLimits, paginate_rest}};

pub fn canonical_action(mut action:ForgeReviewAction)->Result<ForgeReviewAction> {
    match &mut action {
        ForgeReviewAction::SetReviewers{users}
        | ForgeReviewAction::Lifecycle{change:ForgeReviewLifecycleAction::SetAssignees{users}}
        | ForgeReviewAction::Lifecycle{change:ForgeReviewLifecycleAction::SetLabels{labels:users}}=>{users.sort();users.dedup();},
        _=>{},
    }
    validate_action(&action)?;
    Ok(action)
}
pub(crate) fn validate_action(action:&ForgeReviewAction)->Result<()> {
    fn body(v:&str)->Result<()> {if v.len()>128*1024||v.contains('\0'){Err(input("Review text exceeds its bound or contains a NUL."))}else{Ok(())}}
    match action {
        ForgeReviewAction::Update{title,body:description,base_ref}=>{
            if title.is_none()&&description.is_none()&&base_ref.is_none(){return Err(input("Choose a review field to change."));}
            if let Some(v)=title {if v.trim().is_empty()||v.len()>1024||v.chars().any(char::is_control){return Err(input("Enter a nonempty review title."));}}
            if let Some(v)=description{body(v)?;}
            if let Some(v)=base_ref {if v.is_empty()||v.len()>1024||v.starts_with('-')||v.chars().any(char::is_control){return Err(input("Enter a base branch."));}}
        },
        ForgeReviewAction::SetReviewers{users}=>{
            if users.is_empty()||users.len()>15||users.iter().any(|u|u.is_empty()||u.len()>255||u.chars().any(char::is_control)){return Err(input("Choose between 1 and 15 native reviewer identities."));}
            if users.windows(2).any(|pair|pair[0]>=pair[1]){return Err(input("Reviewer identities must be sorted and unique."));}
        },
        ForgeReviewAction::Reply{body:v,..}=>{body(v)?;if v.trim().is_empty()||v.contains("noli-op:"){return Err(input("Enter a reply without reserved operation markers."));}},
        ForgeReviewAction::GithubReview{event,body:v}=>{body(v)?;if (*event!=GithubReviewEvent::Approve&&v.trim().is_empty())||v.contains("noli-op:"){return Err(input("Enter review feedback without reserved operation markers."));}}, 
        ForgeReviewAction::Lifecycle{change}=>super::lifecycle::validate_action(change)?,
        ForgeReviewAction::Comment{change}=>super::comments::validate_action(change)?,
        _=>{},
    }
    Ok(())
}
fn action(op:&ForgeMutationIdentity)->Result<&ForgeReviewAction> {
    let ForgeMutationPayload::Review{action}=&op.payload else{return Err(input("Expected a review journal action."));};
    validate_action(action)?;
    Ok(action)
}
fn expected(op:&ForgeMutationIdentity)->Result<(&str,&str,&str)> {
    match &op.precondition {
        ForgeMutationPrecondition::Review{head_sha,base_sha,updated_at} if valid_sha(head_sha)&&valid_sha(base_sha)&&crate::parse_time_ms(updated_at).is_some()=>Ok((head_sha,base_sha,updated_at)),
        _=>Err(input("Review actions require the displayed head, base and revision.")),
    }
}
// Feedback binds its own comment/thread/position, not the MR activity timestamp.
fn feedback(action:&ForgeReviewAction)->bool {
    if matches!(action,ForgeReviewAction::Comment{change:ForgeReviewCommentAction::PublishDraftReview{event:GithubReviewEvent::Approve|GithubReviewEvent::RequestChanges,..}}) {return false;}
    matches!(action,ForgeReviewAction::Reply{..}|ForgeReviewAction::SetResolved{..}|ForgeReviewAction::Comment{..}|ForgeReviewAction::GithubReview{event:GithubReviewEvent::Comment,..})
}
fn same_action_revision(action:&ForgeReviewAction,left:&ForgeReviewRevision,right:&ForgeReviewRevision)->bool {
    if feedback(action) { return true; }
    // GitLab enforces the approved head itself (`sha`), so unrelated merge
    // request activity cannot falsely conflict with an approval.
    if matches!(action,ForgeReviewAction::GitlabApproval{approve:true}) { return same_revision(left,right); }
    let metadata=matches!(action,ForgeReviewAction::Update{base_ref:None,..});
    (metadata || same_revision(left,right)) && crate::changes::same_timestamp(&left.updated_at,&right.updated_at)
}
fn mutation(method:MutationMethod,path:String,body:Value)->Result<ApiRequest> {
    Ok(ApiRequest::mutation(method,path,Some(serde_json::to_vec(&body).map_err(|_|input("Review payload cannot be encoded."))?)))
}
fn denied()->ForgeError {ForgeError::PermissionDenied("The acting account cannot perform this review action.".into())}
fn marked(op:&ForgeMutationIdentity,body:&str)->String{format!("{body}\n\n{}",marker(op))}
fn thread_id(handle:&ForgeResourceHandle,github:bool)->Result<&str> {
    match (&handle.resource,github){(ForgeResourceId::GithubNode{node_id},true)=>Ok(node_id),(ForgeResourceId::GitlabDiscussion{discussion_id},false)=>Ok(discussion_id),_=>Err(input("Thread belongs to a different provider."))}
}
async fn find_thread(client:&(impl ForgeRequester+?Sized),op:&ForgeMutationIdentity,t:&Target,handle:&ForgeResourceHandle,cancel:&CancellationToken)->Result<ForgeReviewThread> {
    validate_handle(client.origin(),&op.context,handle)?;
    if handle.kind!=ForgeResourceKind::ReviewThread{return Err(input("Select a review thread."));}
    let mut cursor=None;
    for page in 1..=20 {
        let result=threads(client,&op.context,&op.target,t,page,cursor.as_deref(),cancel).await?;
        if let Some(thread)=result.items.into_iter().find(|v|v.handle.same_resource(handle)){return Ok(thread);}
        if result.next_page.is_none(){break;}
        cursor=result.next_cursor;
    }
    Err(ForgeError::NotFound("Thread was not found in this review's bounded discussion pages.".into()))
}
fn undrafted_title(mut title:&str)->&str {
    loop {
        let Some(prefix)=["Draft:","[Draft]","(Draft)","WIP:","[WIP]","(WIP)"].into_iter().find(|prefix|title.get(..prefix.len()).is_some_and(|start|start.eq_ignore_ascii_case(prefix))) else{return title;};
        title=title[prefix.len()..].trim_start();
    }
}
/// Reads permissions and revision before returning exactly one mutation. The journal owns send.
pub async fn prepare(client:&(impl ForgeRequester+?Sized),op:&ForgeMutationIdentity,cancel:&CancellationToken)->Result<ApiRequest> {
    let action=action(op)?;let (head,base,updated)=expected(op)?;
    let t=target(client,&op.context,&op.target,cancel).await?;
    let current=detail(client,&op.target,&t,cancel).await?;
    if current.actor.id!=op.actor.user_id{return Err(denied());}
    let expected_revision=ForgeReviewRevision{head_sha:head.into(),base_sha:base.into(),start_sha:current.revision.start_sha.clone(),updated_at:updated.into()};
    if !same_action_revision(action,&current.revision,&expected_revision){return Err(conflict());}
    let request=match action {
        ForgeReviewAction::Update{title,body,base_ref}=>{
            if !current.permissions.update || (base_ref.is_some() && !current.open){return Err(denied());}
            let mut fields=serde_json::Map::new();
            if let Some(v)=title {
                let value=if t.github {v.clone()} else if current.draft {format!("Draft: {}",undrafted_title(v))} else {undrafted_title(v).to_owned()};
                if value.trim().is_empty(){return Err(input("Enter a title beyond its draft prefix."));}
                fields.insert("title".into(),json!(value));
            }
            if let Some(v)=body{fields.insert(if t.github{"body"}else{"description"}.into(),json!(v));}
            if let Some(v)=base_ref{fields.insert(if t.github{"base"}else{"target_branch"}.into(),json!(v));}
            mutation(if t.github{MutationMethod::Patch}else{MutationMethod::Put},t.api.clone(),Value::Object(fields))?
        },
        ForgeReviewAction::SetDraft{draft}=>{
            if !current.permissions.update || !current.open{return Err(denied());}
            if current.draft==*draft{return Err(ForgeError::Conflict("The review is already in the requested draft state.".into()));}
            if t.github {
                let document=if *draft{"mutation($id:ID!){convertPullRequestToDraft(input:{pullRequestId:$id}){pullRequest{id isDraft}}}"}else{"mutation($id:ID!){markPullRequestReadyForReview(input:{pullRequestId:$id}){pullRequest{id isDraft}}}"};
                ApiRequest::graphql_mutation(document,json!({"id":text(&t.value,"node_id")?}),10)?
            }else{
                let title=undrafted_title(&current.title);
                if title.is_empty(){return Err(input("Set a nonempty title before changing draft state."));}
                mutation(MutationMethod::Put,t.api.clone(),json!({"title":if *draft{format!("Draft: {title}")}else{title.into()}}))?
            }
        },
        ForgeReviewAction::SetReviewers{users}=>{
            if !current.permissions.request_reviewers{return Err(denied());}
            if t.github{mutation(MutationMethod::Post,format!("{}/requested_reviewers",t.api),json!({"reviewers":users}))?}
            else{
                let ids=users.iter().map(|v|v.parse::<u64>().ok().filter(|v|*v>0).ok_or_else(||input("GitLab reviewers require native numeric user IDs."))).collect::<Result<Vec<_>>>()?;
                mutation(MutationMethod::Put,t.api.clone(),json!({"reviewer_ids":ids}))?
            }
        },
        ForgeReviewAction::Reply{thread,body}=>{
            let selected=find_thread(client,op,&t,thread,cancel).await?;
            if !current.permissions.comment||!selected.can_reply{return Err(denied());}
            let id=thread_id(thread,t.github)?;
            if t.github {ApiRequest::graphql_mutation("mutation($id:ID!,$body:String!){addPullRequestReviewThreadReply(input:{pullRequestReviewThreadId:$id,body:$body}){comment{id}}}",json!({"id":id,"body":marked(op,body)}),10)?}
            else{mutation(MutationMethod::Post,format!("{}/discussions/{}/notes",t.api,enc(id)),json!({"body":marked(op,body)}))?}
        },
        ForgeReviewAction::SetResolved{thread,resolved}=>{
            let selected=find_thread(client,op,&t,thread,cancel).await?;
            if if *resolved{!selected.can_resolve}else{!selected.can_unresolve}{return Err(denied());}
            let id=thread_id(thread,t.github)?;
            if t.github {
                ApiRequest::graphql_mutation(if *resolved{"mutation($id:ID!){resolveReviewThread(input:{threadId:$id}){thread{id isResolved}}}"}else{"mutation($id:ID!){unresolveReviewThread(input:{threadId:$id}){thread{id isResolved}}}"},json!({"id":id}),10)?
            }else{mutation(MutationMethod::Put,format!("{}/discussions/{}",t.api,enc(id)),json!({"resolved":resolved}))?}
        },
        ForgeReviewAction::GithubReview{event,body}=>{
            if !t.github{return Err(ForgeError::Unsupported("GitLab approvals are separate from GitHub review events.".into()));}
            if if *event==GithubReviewEvent::Comment{!current.permissions.comment}else{!current.permissions.github_review}{return Err(denied());}
            let event=match event{GithubReviewEvent::Approve=>"APPROVE",GithubReviewEvent::RequestChanges=>"REQUEST_CHANGES",GithubReviewEvent::Comment=>"COMMENT"};
            mutation(MutationMethod::Post,format!("{}/reviews",t.api),json!({"commit_id":head,"event":event,"body":marked(op,body)}))?
        },
        ForgeReviewAction::GitlabApproval{approve}=>{
            if t.github{return Err(ForgeError::Unsupported("GitHub uses explicit review events, not GitLab approvals.".into()));}
            if if *approve{current.permissions.gitlab_approve!=Some(true)}else{current.permissions.gitlab_unapprove!=Some(true)}{return Err(denied());}
            mutation(MutationMethod::Post,format!("{}/{}",t.api,if *approve{"approve"}else{"unapprove"}),if *approve{json!({"sha":head})}else{json!({})})?
        },
        ForgeReviewAction::Lifecycle{change}=>super::lifecycle::prepare(client,op,&t,&current,change,cancel).await?,
        ForgeReviewAction::Comment{change}=>super::comments::prepare(client,op,&t,&current,change,cancel).await?,
    };
    // Recheck native identity and action-specific evidence after asynchronous permission reads.
    let latest=target(client,&op.context,&op.target,cancel).await?;
    if !same_action_revision(action,&revision(&latest)?,&current.revision){return Err(conflict());}
    if let ForgeReviewAction::Comment{change}=action {super::comments::check_action_position(&latest,change)?;}
    Ok(request)
}
fn unknown()->Reconciliation{Reconciliation::Unknown("No exact provider evidence was found. The operation was not replayed.".into())}
fn receipt(op:&ForgeMutationIdentity,head:&str,native_id:Option<String>)->Reconciliation {
    Reconciliation::Acknowledged(ForgeMutationEvidence::Review{receipt:ForgeReviewReceipt{head_sha:head.into(),native_id,actor_id:op.actor.user_id.clone()}})
}
/// Restart and lost-response recovery is read-only. Absence never permits another send.
pub async fn reconcile(client:&(impl ForgeRequester+?Sized),op:&ForgeMutationIdentity,cancel:&CancellationToken)->Result<Reconciliation> {
    let action=action(op)?;let(head,base,_)=expected(op)?;
    if let ForgeReviewAction::Lifecycle{change}=action {
        return super::lifecycle::reconcile(client,op,change,cancel).await;
    }
    let t=target(client,&op.context,&op.target,cancel).await?;
    let current=revision(&t)?;
    if !feedback(action) && !matches!(action,ForgeReviewAction::Update{..}) && (current.head_sha!=head||current.base_sha!=base){return Ok(Reconciliation::Conflict("The review diff identity changed before its outcome could be established.".into()));}
    let ack=match action {
        ForgeReviewAction::Update{title,body,base_ref}=>{
            let actual_title=text(&t.value,"title")?;
            title.as_ref().is_none_or(|v|if t.github {actual_title==v} else {crate::issue_writes::stored_title(false,undrafted_title(actual_title),undrafted_title(v))})
                && body.as_ref().is_none_or(|v|crate::issue_writes::stored_description(t.github,t.value[if t.github{"body"}else{"description"}].as_str().unwrap_or(""),v))
                && base_ref.as_ref().is_none_or(|v|if t.github{t.value["base"]["ref"].as_str()==Some(v)}else{t.value["target_branch"].as_str()==Some(v)})
        },
        ForgeReviewAction::SetDraft{draft}=>t.value["draft"].as_bool()==Some(*draft),
        ForgeReviewAction::SetReviewers{users}=>{
            let values=t.value[if t.github{"requested_reviewers"}else{"reviewers"}].as_array().ok_or_else(||bad("Reviewers are missing."))?;
            let actual=values.iter().map(|v|if t.github{text(v,"login").map(str::to_owned)}else{id(v,"id")}).collect::<Result<Vec<_>>>()?;
            users.iter().all(|u|actual.contains(u))&&(t.github||actual.len()==users.len())
        },
        ForgeReviewAction::Reply{thread,body}=>{
            let selected=find_thread(client,op,&t,thread,cancel).await?;
            let expected_body=marked(op,body);
            let matches=selected.comments.iter().filter(|c|c.body==expected_body&&c.author.as_ref().is_some_and(|a|a.id==op.actor.user_id)).collect::<Vec<_>>();
            if selected.comments_truncated || !same_action_revision(action,&revision(&target(client,&op.context,&op.target,cancel).await?)?,&current){return Ok(unknown());}
            return Ok(if matches.len()==1{receipt(op,head,Some(matches[0].id.clone()))}else{unknown()});
        },
        ForgeReviewAction::SetResolved{thread,resolved}=>find_thread(client,op,&t,thread,cancel).await?.resolved==*resolved,
        ForgeReviewAction::GithubReview{event,body}=>{
            if !t.github{return Err(input("Review event belongs to GitHub."));}
            let result=paginate_rest::<Value>(client,ApiRequest::get(format!("{}/reviews",t.api)),"",PageLimits{max_pages:20,max_items:1000},cancel).await?;
            let wanted=match event{GithubReviewEvent::Approve=>"APPROVED",GithubReviewEvent::RequestChanges=>"CHANGES_REQUESTED",GithubReviewEvent::Comment=>"COMMENTED"};
            let expected_body=marked(op,body);
            let matches=result.items.iter().filter(|v|v["commit_id"].as_str()==Some(head)&&v["state"].as_str()==Some(wanted)&&v["body"].as_str()==Some(&expected_body)&&id(&v["user"],"id").ok().as_deref()==Some(&op.actor.user_id)).collect::<Vec<_>>();
            if !same_action_revision(action,&revision(&target(client,&op.context,&op.target,cancel).await?)?,&current){return Ok(unknown());}
            return Ok(if result.truncation.is_none()&&matches.len()==1{receipt(op,head,Some(id(matches[0],"id")?))}else{unknown()});
        },
        ForgeReviewAction::GitlabApproval{approve}=>{
            if t.github{return Err(input("Approval belongs to GitLab."));}
            let approvals=get(client,format!("{}/approvals",t.api),cancel).await?;
            let approved=approvals["approved_by"].as_array().ok_or_else(||bad("Approval state is incomplete."))?.iter().any(|v|id(&v["user"],"id").ok().as_deref()==Some(&op.actor.user_id));
            // Approval endpoints expose current actor state, not an operation receipt.
            approved==*approve
        },
        ForgeReviewAction::Lifecycle{..}=>unreachable!("lifecycle recovery is handled before resolving a review"),
        ForgeReviewAction::Comment{change}=>return super::comments::reconcile(client,op,&t,change,cancel).await,
    };
    if !same_action_revision(action,&revision(&target(client,&op.context,&op.target,cancel).await?)?,&current){return Ok(unknown());}
    Ok(if ack{receipt(op,head,None)}else{unknown()})
}
