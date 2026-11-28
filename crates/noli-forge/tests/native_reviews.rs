//! Stateful disposable providers exercise actual native transport and review consumers.
//! These are regressions, not evidence of a live GitHub/GitLab qualification.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::{sync::Arc, time::Duration};
use noli_forge::{ForgeError, mutations::{self,Reconciliation}, reviews, transport::{ActorContext,BearerCredential,ForgeClient,NativeTransport,TransportConfig}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value,json};
use tokio::{io::{AsyncReadExt,AsyncWriteExt},net::TcpListener};
use tokio_util::sync::CancellationToken;
type Result<T,E=Box<dyn std::error::Error+Send+Sync>>=std::result::Result<T,E>;
const HEAD:&str="1111111111111111111111111111111111111111";
const BASE:&str="2222222222222222222222222222222222222222";
const UPDATED:&str="2026-10-12T12:00:00Z";
#[derive(Default)]
struct State { title:String,body:String,base:String,draft:bool,resolved:bool,approved:bool,reviewers:Vec<Value>,comments:Vec<Value>,reviews:Vec<Value>,effects:usize,drop_reply:bool,deny:bool,wrong_parent:bool,moved:bool,truncated:bool,change_after_files:bool,author_is_actor:bool,omit_approval_capability:bool,timestamps:std::collections::VecDeque<String> }
struct Fixture {origin:ForgeOrigin,state:Arc<Mutex<State>>,stop:CancellationToken}
impl Drop for Fixture {fn drop(&mut self){self.stop.cancel();}}
impl Fixture {
    async fn start(github:bool)->Result<Self> {
        let listener=TcpListener::bind("127.0.0.1:0").await?;
        let base=format!("http://{}",listener.local_addr()?);
        let origin=ForgeOrigin { artifact_registry_base: None, id:ForgeOriginId(base.clone()),provider:if github{ForgeKind::Github}else{ForgeKind::Gitlab},web_base:base.clone(),rest_base:format!("{base}/api/{}",if github{"v3"}else{"v4"}),graphql_base:github.then(||format!("{base}/api/graphql")),ca_policy:None,revision:1 };
        let state=Arc::new(Mutex::new(State{title:"Review".into(),body:"Description".into(),base:"main".into(),..State::default()}));
        let shared=state.clone();let stop=CancellationToken::new();let cancelled=stop.clone();
        tokio::spawn(async move {loop {
            let accepted=tokio::select!{_=cancelled.cancelled()=>return,result=listener.accept()=>result};
            let Ok((mut socket,_))=accepted else{return;};let state=shared.clone();let base=base.clone();
            tokio::spawn(async move {
                let mut bytes=Vec::new();let mut chunk=[0u8;4096];
                let end=loop {let n=socket.read(&mut chunk).await.unwrap_or(0);if n==0||bytes.len()>2*1024*1024{return;}bytes.extend_from_slice(&chunk[..n]);if let Some(end)=bytes.windows(4).position(|v|v==b"\r\n\r\n"){break end+4;}};
                let headers=String::from_utf8_lossy(&bytes[..end]).to_string();
                let mut first=headers.lines().next().unwrap().split_ascii_whitespace();let method=first.next().unwrap();let path=first.next().unwrap().split('?').next().unwrap();
                let header=|key:&str|headers.lines().filter_map(|v|v.split_once(':')).find(|(k,_)|k.eq_ignore_ascii_case(key)).map(|(_,v)|v.trim());
                assert_eq!(header("authorization"),Some("Bearer disposable-review-token"));
                let length=header("content-length").and_then(|v|v.parse::<usize>().ok()).unwrap_or(0);
                if length>1024*1024{return;}
                while bytes.len()<end+length {let n=socket.read(&mut chunk).await.unwrap_or(0);if n==0{return;}bytes.extend_from_slice(&chunk[..n]);}
                let body=if length==0{Value::Null}else{serde_json::from_slice(&bytes[end..end+length]).unwrap()};
                let (status,value,drop_reply)={let mut s=state.lock();let before=s.effects;let (status,value)=route(&mut s,github,method,path,&body,&base);let drop_reply=s.effects>before&&s.drop_reply;if drop_reply{s.drop_reply=false;}(status,value,drop_reply)};
                if drop_reply{return;}
                let body=serde_json::to_vec(&value).unwrap();let header=format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
                let _=socket.write_all(header.as_bytes()).await;let _=socket.write_all(&body).await;
            });
        }});
        Ok(Self{origin,state,stop})
    }
    fn client(&self)->Result<ForgeClient>{
        Ok(NativeTransport::new(TransportConfig{allow_loopback_http:true,mutation_spacing:Duration::ZERO,requests_per_window:10000,max_read_retries:0,..TransportConfig::default()})?.client(self.origin.clone(),None,ActorContext::Account{id:ForgeAccountId("019a12a0-0000-7000-8000-000000000181".into()),credential:BearerCredential::new("disposable-review-token")?})?)
    }
    fn operation(&self,action:ForgeReviewAction)->Result<ForgeMutationIdentity>{
        let github=self.origin.provider==ForgeKind::Github;
        let account=ForgeAccountId("019a12a0-0000-7000-8000-000000000181".into());
        let repository=if github{StableRepositoryId::Github{repository_id:"71".into(),node_id:"repo-node".into()}}else{StableRepositoryId::Gitlab{project_id:"71".into()}};
        let target=ForgeResourceHandle{origin:self.origin.id.clone(),account:account.clone(),repository:repository.clone(),kind:ForgeResourceKind::Review,resource:if github{ForgeResourceId::Github{id:"170".into(),node_id:Some("review-node".into()),number:Some("17".into())}}else{ForgeResourceId::Gitlab{id:"170".into(),number:Some("17".into())}},web_url:format!("{}/group/repo/{}",self.origin.web_base,if github{"pull/17"}else{"-/merge_requests/17"})};
        let payload=mutations::canonical_payload(ForgeMutationPayload::Review{action})?;
        Ok(ForgeMutationIdentity{operation_id:"019a12a0-0000-7000-8000-000000000181".into(),command_id:"review-command".into(),subject:ForgeApprovalSubject::Thread{thread_id:"disposable-thread".into()},owner:ForgeMutationOwner::Rpc{session_id:"disposable-session".into()},actor:ForgeActingIdentity{origin:self.origin.id.clone(),account:account.clone(),user_id:"19".into(),login:"actor".into(),authorization_generation:1,binding_generation:Some(1)},context:ForgeCacheContext{repository:ForgeRepositoryRef{origin:self.origin.id.clone(),id:repository},account,authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None},target,payload_digest:mutations::payload_digest(&payload)?,payload,precondition:ForgeMutationPrecondition::Review{head_sha:HEAD.into(),base_sha:BASE.into(),updated_at:UPDATED.into()}})
    }
    fn thread(&self)->Result<ForgeResourceHandle>{
        let mut handle=self.operation(ForgeReviewAction::SetDraft{draft:true})?.target;
        handle.kind=ForgeResourceKind::ReviewThread;
        handle.resource=if self.origin.provider==ForgeKind::Github{ForgeResourceId::GithubNode{node_id:"thread-node".into()}}else{ForgeResourceId::GitlabDiscussion{discussion_id:"discussion-id".into()}};
        Ok(handle)
    }
}
fn route(s:&mut State,github:bool,method:&str,path:&str,body:&Value,base:&str)->(u16,Value){
    let actor=if github{json!({"id":19,"login":"actor","databaseId":19})}else{json!({"id":19,"username":"actor"})};
    if path.ends_with("/user"){return(200,actor);}
    if path.ends_with("/repositories/71")||path.ends_with("/projects/71"){
        return(200,if github{json!({"id":71,"node_id":"repo-node","full_name":"group/repo","html_url":format!("{base}/group/repo"),"default_branch":"main","fork":false})}else{json!({"id":71,"path_with_namespace":"group/repo","web_url":format!("{base}/group/repo"),"default_branch":"main","permissions":{"project_access":{"access_level":if s.deny{10}else{30}}}})});
    }
    if path.ends_with("/graphql"){
        let query=body["query"].as_str().unwrap();let vars=&body["variables"];
        if query.starts_with("mutation"){
            if s.deny{return(403,json!({"message":"forbidden"}));}
            s.effects+=1;
            if query.contains("convertPullRequestToDraft"){s.draft=true;return(200,json!({"data":{"convertPullRequestToDraft":{"pullRequest":{"id":"review-node","isDraft":true}}}}));}
            if query.contains("markPullRequestReadyForReview"){s.draft=false;return(200,json!({"data":{"markPullRequestReadyForReview":{"pullRequest":{"id":"review-node","isDraft":false}}}}));}
            if query.contains("addPullRequestReviewThreadReply"){
                assert_eq!(vars["id"],"thread-node");s.comments.push(json!({"id":"comment-node","body":vars["body"],"createdAt":UPDATED,"author":{"login":"actor","databaseId":19}}));
                return(200,json!({"data":{"addPullRequestReviewThreadReply":{"comment":{"id":"comment-node"}}}}));
            }
            let field=if query.contains("unresolveReviewThread"){s.resolved=false;"unresolveReviewThread"}else{s.resolved=true;"resolveReviewThread"};
            assert_eq!(vars["id"],"thread-node");return(200,json!({"data":{field:{"thread":{"id":"thread-node","isResolved":s.resolved}}}}));
        }
        if query.contains("viewerCanUpdate"){return(200,json!({"data":{"node":{"id":"review-node","viewerCanUpdate":!s.deny,"reviewDecision":if s.approved { "APPROVED" } else { "REVIEW_REQUIRED" }}}}));}
        return(200,json!({"data":{"node":{"id":"review-node","reviewThreads":{"nodes":[{"id":if s.wrong_parent{"other-thread"}else{"thread-node"},"path":"src/<script>.rs","line":7,"isOutdated":false,"isResolved":s.resolved,"viewerCanReply":!s.deny,"viewerCanResolve":!s.deny&&!s.resolved,"viewerCanUnresolve":!s.deny&&s.resolved,"comments":{"nodes":s.comments,"pageInfo":{"hasNextPage":s.truncated}}}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}));
    }
    let review=if github{"/pulls/17"}else{"/merge_requests/17"};
    if path.ends_with(review){
        if matches!(method,"PATCH"|"PUT"){
            if s.deny{return(403,json!({}));}s.effects+=1;
            if let Some(title)=body["title"].as_str(){s.title=if github{title.into()}else{title.trim_matches([' ','\t','\n','\r','\u{b}','\u{c}','\0']).into()};s.draft=title.starts_with("Draft: ");}
            if let Some(v)=body[if github{"body"}else{"description"}].as_str(){s.body=if github{v.into()}else{v.replace("\r\n","\n").trim_end_matches([' ','\t','\n','\r','\u{b}','\u{c}','\0']).into()};}
            if let Some(v)=body[if github{"base"}else{"target_branch"}].as_str(){s.base=v.into();}
            if let Some(v)=body["reviewer_ids"].as_array(){assert!(v.iter().all(|v|v.as_u64().is_some()));s.reviewers=v.iter().map(|id|json!({"id":id,"username":format!("user{id}")})).collect();}
        }
        let author=if s.author_is_actor{19}else{20};let head=if s.moved{BASE}else{HEAD};
        let updated = s.timestamps.front().cloned().unwrap_or_else(|| UPDATED.into());
        if s.timestamps.len() > 1 { s.timestamps.pop_front(); }
        return(200,if github{json!({"id":170,"node_id":"review-node","number":17,"title":s.title,"body":s.body,"state":"open","draft":s.draft,"updated_at":updated,"user":{"id":author,"login":"author"},"head":{"sha":head,"ref":"topic"},"base":{"sha":BASE,"ref":s.base,"repo":{"id":71}},"requested_reviewers":s.reviewers})}else{json!({"id":170,"iid":17,"target_project_id":71,"title":s.title,"description":s.body,"state":"opened","draft":s.draft,"updated_at":updated,"author":{"id":author,"username":"author"},"sha":head,"diff_refs":{"head_sha":head,"base_sha":BASE,"start_sha":BASE},"source_branch":"topic","target_branch":s.base,"reviewers":s.reviewers})});
    }
    if path.ends_with("/requested_reviewers")&&method=="POST"{s.effects+=1;s.reviewers=body["reviewers"].as_array().unwrap().iter().map(|v|json!({"id":42,"login":v})).collect();return(201,json!({}));}
    if path.ends_with("/reviews"){
        if method=="POST"{s.effects+=1;assert_eq!(body["commit_id"],HEAD);s.reviews.push(json!({"id":301,"user":actor,"body":body["body"],"commit_id":HEAD,"state":match body["event"].as_str().unwrap(){"APPROVE"=>"APPROVED","REQUEST_CHANGES"=>"CHANGES_REQUESTED",_=>"COMMENTED"}}));}
        return(200,json!(s.reviews));
    }
    if path.ends_with("/approvals"){
        if s.omit_approval_capability{return(200,json!({"approved_by":[]}));}
        return(200,json!({"approvals_required":2,"approvals_left":if s.approved {1}else{2},"user_can_approve":!s.deny,"user_has_approved":s.approved,"approved_by":if s.approved{vec![json!({"user":actor})]}else{vec![]}}));
    }
    if path.ends_with("/approve")||path.ends_with("/unapprove"){
        s.effects+=1;s.approved=path.ends_with("/approve");if s.approved{assert_eq!(body["sha"],HEAD);}return(201,json!({}));
    }
    if path.ends_with("/discussions/discussion%2Did/notes")&&method=="POST"{s.effects+=1;s.comments.push(json!({"id":301,"body":body["body"],"created_at":UPDATED,"author":actor}));return(201,json!({"id":301}));}
    if path.ends_with("/discussions/discussion%2Did")&&method=="PUT"{s.effects+=1;s.resolved=body["resolved"].as_bool().unwrap();return(200,json!({}));}
    if path.ends_with("/discussions"){
        let first=json!({"id":300,"body":"<img src=x onerror=alert(1)>","created_at":UPDATED,"author":actor,"system":false,"resolvable":true,"resolved":s.resolved,"position":{"head_sha":HEAD,"new_path":"src/lib.rs","new_line":7}});
        let mut notes=vec![first];notes.extend(s.comments.clone());return(200,json!([{"id":if s.wrong_parent{"other-discussion"}else{"discussion-id"},"individual_note":false,"notes":notes}]));
    }
    if path.ends_with("/files")||path.ends_with("/diffs"){
        if s.change_after_files{s.moved=true;}
        return(200,if github{json!([{"filename":"src/<script>.rs","status":"modified","patch":"@@ -1 +1 @@\n-old\n+<script>bad()</script>"}])}else{json!([{"new_path":"src/<script>.rs","old_path":"src/lib.rs","diff":"@@ -1 +1 @@\n-old\n+<script>bad()</script>","renamed_file":true}])});
    }
    (404,json!({"message":"unknown fixture endpoint"}))
}

#[tokio::test]
async fn native_review_detail_exposes_provider_approvals()->Result<()> {
    for github in [true, false] {
        let fixture = Fixture::start(github).await?;
        fixture.state.lock().approved = true;
        let op = fixture.operation(ForgeReviewAction::SetDraft { draft: true })?;
        let result = reviews::read(&fixture.client()?, &op.context, &ForgeReviewRead::Detail { handle: op.target }, &CancellationToken::new()).await?;
        let ForgeReviewData::Detail(detail) = result else { panic!("expected detail") };
        let value = serde_json::to_value(detail)?;
        if github { assert_eq!(value["approvals"]["review_decision"], "APPROVED"); }
        else {
            assert_eq!(value["approvals"]["approvals_required"], 2);
            assert_eq!(value["approvals"]["approvals_left"], 1);
            assert_eq!(value["approvals"]["approved_by"][0]["login"], "actor");
        }
        assert_eq!(fixture.state.lock().effects, 0);
    }
    Ok(())
}

#[tokio::test]
async fn review_timestamp_preconditions_compare_instants_for_both_providers()->Result<()> {
    let equivalent = ["2026-10-17T11:25:30.590Z", "2026-10-17T11:25:30.590+00:00", "2026-10-17T07:25:30.590-04:00"];
    for github in [true, false] {
        let fixture = Fixture::start(github).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        for observed in equivalent {
            for expected in equivalent.into_iter().chain(["2026-10-17T11:25:30.590000001Z"]) {
                let mut op = fixture.operation(ForgeReviewAction::SetDraft { draft: true })?;
                op.precondition = ForgeMutationPrecondition::Review { head_sha: HEAD.into(), base_sha: BASE.into(), updated_at: expected.into() };
                fixture.state.lock().timestamps = [observed, equivalent[2]].map(Into::into).into();
                let prepared = mutations::prepare(&client, &op, &cancel).await;
                if equivalent.contains(&expected) {
                    mutations::dispatch(&client, prepared?, &cancel).await?;
                    assert!(fixture.state.lock().draft);
                    // Reset only the disposable provider's draft for the next write.
                    fixture.state.lock().draft = false;
                } else {
                    assert!(matches!(prepared, Err(ForgeError::Conflict(_))), "github={github}: {observed} vs {expected}");
                }
                let revision = ForgeReviewRevision { head_sha: HEAD.into(), base_sha: BASE.into(), start_sha: (!github).then(|| BASE.into()), updated_at: expected.into() };
                for read in [ForgeReviewRead::Files { handle: op.target.clone(), revision: revision.clone(), page: 1 }, ForgeReviewRead::Threads { handle: op.target.clone(), page: 1, cursor: None }] {
                    fixture.state.lock().timestamps = [observed, equivalent[2]].map(Into::into).into();
                    let result = reviews::read(&client, &op.context, &read, &cancel).await;
                    assert!(result.is_ok(),"activity timestamps do not identify a diff or feedback: github={github}: {result:?}");
                }
            }
        }
        assert_eq!(fixture.state.lock().effects, 9);
        // The second observation must still reject an actual sub-millisecond change.
        let op = fixture.operation(ForgeReviewAction::SetDraft { draft: true })?;
        fixture.state.lock().timestamps = [UPDATED, "2026-10-12T12:00:00.000000001Z"].map(Into::into).into();
        assert!(matches!(mutations::prepare(&client, &op, &cancel).await, Err(ForgeError::Conflict(_))));
        assert_eq!(fixture.state.lock().effects, 9);
    }
    Ok(())
}
#[tokio::test]
async fn every_provider_action_recovers_lost_ack_without_replay()->Result<()> {
    for github in [true,false] {
        let fixture=Fixture::start(github).await?;
        let actions=vec![
            ForgeReviewAction::Update{title:Some("Edited review".into()),body:Some("Explicit description".into()),base_ref:Some("release".into())},
            ForgeReviewAction::SetDraft{draft:true},ForgeReviewAction::SetDraft{draft:false},
            ForgeReviewAction::SetReviewers{users:vec![if github{"reviewer"}else{"42"}.into()]},
            ForgeReviewAction::Reply{thread:fixture.thread()?,body:"Reviewed this revision".into()},
            ForgeReviewAction::SetResolved{thread:fixture.thread()?,resolved:true},ForgeReviewAction::SetResolved{thread:fixture.thread()?,resolved:false},
        ];
        let mut actions=actions;
        if github {for event in [GithubReviewEvent::Approve,GithubReviewEvent::RequestChanges,GithubReviewEvent::Comment]{actions.push(ForgeReviewAction::GithubReview{event,body:"Review feedback".into()});}}
        else {actions.extend([ForgeReviewAction::GitlabApproval{approve:true},ForgeReviewAction::GitlabApproval{approve:false}]);}
        for action in actions {
            let op=fixture.operation(action)?;let before=fixture.state.lock().effects;
            fixture.state.lock().drop_reply=true;
            let client=fixture.client()?;
            let prepared=mutations::prepare(&client,&op,&CancellationToken::new()).await?;
            assert!(mutations::dispatch(&client,prepared,&CancellationToken::new()).await.is_err());
            assert_eq!(fixture.state.lock().effects,before+1);
            // Recreate transport and immutable journal identity as after process restart.
            let captured:ForgeMutationIdentity=serde_json::from_slice(&serde_json::to_vec(&op)?)?;
            for _ in 0..2 {
                assert!(matches!(mutations::reconcile(&fixture.client()?,&captured,&CancellationToken::new()).await?,Reconciliation::Acknowledged(ForgeMutationEvidence::Review{..})));
                assert_eq!(fixture.state.lock().effects,before+1,"reconciliation must never send");
            }
        }
    }
    Ok(())
}
#[tokio::test]
async fn stale_heads_permissions_and_wrong_parent_threads_never_send()->Result<()> {
    for github in [true,false]{
        let fixture=Fixture::start(github).await?;let client=fixture.client()?;
        let op=fixture.operation(ForgeReviewAction::SetDraft{draft:true})?;
        fixture.state.lock().moved=true;
        assert!(matches!(mutations::prepare(&client,&op,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
        fixture.state.lock().moved=false;fixture.state.lock().deny=true;
        assert!(matches!(mutations::prepare(&client,&op,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
        fixture.state.lock().deny=false;fixture.state.lock().wrong_parent=true;
        let op=fixture.operation(ForgeReviewAction::Reply{thread:fixture.thread()?,body:"No cross-review reply".into()})?;
        assert!(matches!(mutations::prepare(&client,&op,&CancellationToken::new()).await,Err(ForgeError::NotFound(_))));
        assert_eq!(fixture.state.lock().effects,0);
    }
    Ok(())
}
#[tokio::test]
async fn pinned_diff_reader_rejects_a_push_during_fetch()->Result<()> {
    for github in [true,false]{
        let fixture=Fixture::start(github).await?;let client=fixture.client()?;let op=fixture.operation(ForgeReviewAction::SetDraft{draft:true})?;
        let ForgeReviewData::Detail(detail)=reviews::read(&client,&op.context,&ForgeReviewRead::Detail{handle:op.target.clone()},&CancellationToken::new()).await? else{panic!("detail");};
        fixture.state.lock().change_after_files=true;
        assert!(matches!(reviews::read(&client,&op.context,&ForgeReviewRead::Files{handle:op.target,revision:detail.revision,page:1},&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
        assert_eq!(fixture.state.lock().effects,0);
    }
    Ok(())
}
#[tokio::test]
async fn unknown_and_edited_or_truncated_markers_do_not_acknowledge()->Result<()> {
    let fixture=Fixture::start(true).await?;let client=fixture.client()?;
    let op=fixture.operation(ForgeReviewAction::Reply{thread:fixture.thread()?,body:"Exact reply".into()})?;
    assert!(matches!(mutations::reconcile(&client,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
    let prepared=mutations::prepare(&client,&op,&CancellationToken::new()).await?;
    mutations::dispatch(&client,prepared,&CancellationToken::new()).await?;
    fixture.state.lock().truncated=true;
    assert!(matches!(mutations::reconcile(&client,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
    fixture.state.lock().truncated=false;fixture.state.lock().comments[0]["body"]=json!("Edited text");
    assert!(matches!(mutations::reconcile(&client,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
    assert_eq!(fixture.state.lock().effects,1);
    Ok(())
}
#[tokio::test]
async fn github_self_approval_is_denied_but_comment_is_distinct()->Result<()> {
    let fixture=Fixture::start(true).await?;fixture.state.lock().author_is_actor=true;let client=fixture.client()?;
    for event in [GithubReviewEvent::Approve,GithubReviewEvent::RequestChanges]{
        let op=fixture.operation(ForgeReviewAction::GithubReview{event,body:"Feedback".into()})?;
        assert!(matches!(mutations::prepare(&client,&op,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
    }
    let op=fixture.operation(ForgeReviewAction::GithubReview{event:GithubReviewEvent::Comment,body:"Author comment".into()})?;
    let prepared=mutations::prepare(&client,&op,&CancellationToken::new()).await?;
    mutations::dispatch(&client,prepared,&CancellationToken::new()).await?;
    assert_eq!(fixture.state.lock().effects,1);
    Ok(())
}
#[test]
fn review_actions_never_receive_low_impact_grants(){
    assert_eq!(ForgeWriteClass::of(&ForgeMutationPayload::Review{action:ForgeReviewAction::SetDraft{draft:true}}).tier(),ForgeApprovalTier::Operation);
}

#[tokio::test]
async fn unknown_capabilities_and_other_provider_actions_never_send()->Result<()> {
    for github in [true,false]{
        let fixture=Fixture::start(github).await?;let client=fixture.client()?;
        let action=if github{ForgeReviewAction::GitlabApproval{approve:true}}else{ForgeReviewAction::GithubReview{event:GithubReviewEvent::Approve,body:String::new()}};
        let op=fixture.operation(action)?;
        assert!(matches!(mutations::prepare(&client,&op,&CancellationToken::new()).await,Err(ForgeError::Unsupported(_))));
        if !github {
            fixture.state.lock().omit_approval_capability=true;
            let op=fixture.operation(ForgeReviewAction::GitlabApproval{approve:true})?;
            let ForgeReviewData::Detail(detail)=reviews::read(&client,&op.context,&ForgeReviewRead::Detail{handle:op.target.clone()},&CancellationToken::new()).await? else{panic!("detail");};
            assert_eq!(detail.permissions.gitlab_approve,None);
            assert!(matches!(mutations::prepare(&client,&op,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
        }
        assert_eq!(fixture.state.lock().effects,0);
    }
    Ok(())
}

#[tokio::test]
async fn gitlab_ready_removes_legacy_draft_prefixes_without_rewriting_body()->Result<()> {
    for title in ["Draft: Review","[Draft] Review","(Draft) Review","WIP: Review","draft: Review"]{
        let fixture=Fixture::start(false).await?;let client=fixture.client()?;
        {let mut state=fixture.state.lock();state.title=title.into();state.draft=true;}
        let op=fixture.operation(ForgeReviewAction::SetDraft{draft:false})?;
        let prepared=mutations::prepare(&client,&op,&CancellationToken::new()).await?;
        mutations::dispatch(&client,prepared,&CancellationToken::new()).await?;
        let state=fixture.state.lock();assert_eq!(state.title,"Review");assert_eq!(state.body,"Description");assert!(!state.draft);
    }
    Ok(())
}

#[tokio::test]
async fn unrelated_activity_does_not_invalidate_review_feedback()->Result<()> {
    for github in [false,true] {
        let fixture=Fixture::start(github).await?;let client=fixture.client()?;
        let op=fixture.operation(ForgeReviewAction::Reply{thread:fixture.thread()?,body:"Feedback".into()})?;
        fixture.state.lock().timestamps.push_back("2026-10-12T12:01:00Z".into());
        reviews::read(&client,&op.context,&ForgeReviewRead::Threads{handle:op.target.clone(),page:1,cursor:None},&CancellationToken::new()).await?;
        mutations::prepare(&client,&op,&CancellationToken::new()).await?;
    }
    Ok(())
}

#[tokio::test]
async fn gitlab_description_reconciles_normalized_text_after_head_moves()->Result<()> {
    let fixture=Fixture::start(false).await?;let client=fixture.client()?;
    let op=fixture.operation(ForgeReviewAction::Update{title:Some(" Normalized title ".into()),body:Some("First\r\nSecond\r\n".into()),base_ref:None})?;
    let cancel=CancellationToken::new();
    fixture.state.lock().moved=true;
    mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await?,&cancel).await?;
    assert_eq!(fixture.state.lock().body,"First\nSecond");
    assert!(matches!(mutations::reconcile(&client,&op,&cancel).await?,Reconciliation::Acknowledged(_)));
    for changed in [" First\nSecond","First\nSecond\u{a0}","Different content"] {
        fixture.state.lock().body=changed.into();
        assert!(matches!(mutations::reconcile(&client,&op,&cancel).await?,Reconciliation::Unknown(_)),"normalization must not acknowledge {changed:?}");
    }
    Ok(())
}

#[tokio::test]
async fn gitlab_approval_binds_the_head_not_merge_request_activity()->Result<()> {
    let fixture=Fixture::start(false).await?;let client=fixture.client()?;let cancel=CancellationToken::new();
    // A later note or label moved the merge request's activity timestamp.
    fixture.state.lock().timestamps=std::collections::VecDeque::from(["2026-10-12T12:05:00Z".to_owned()]);
    let op=fixture.operation(ForgeReviewAction::GitlabApproval{approve:true})?;
    mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await?,&cancel).await?;
    assert!(fixture.state.lock().approved,"GitLab checks the approved head through `sha`");
    let op=fixture.operation(ForgeReviewAction::GitlabApproval{approve:false})?;
    assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::Conflict(_))),"unapprove still binds the displayed revision");
    fixture.state.lock().moved=true;
    let op=fixture.operation(ForgeReviewAction::GitlabApproval{approve:true})?;
    assert!(matches!(mutations::prepare(&client,&op,&cancel).await,Err(ForgeError::Conflict(_))),"a pushed head refuses the approval");
    assert_eq!(fixture.state.lock().effects,1);
    Ok(())
}
