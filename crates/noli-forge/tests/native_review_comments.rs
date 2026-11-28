//! Disposable native-provider fixtures for comments and drafts. No live-provider claim.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::{sync::Arc,time::Duration};
use noli_forge::{ForgeError,mutations::{self,Reconciliation},reviews,transport::{ActorContext,BearerCredential,ForgeClient,NativeTransport,TransportConfig}};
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
struct State {updated_at:Option<String>,notes:Vec<Value>,drafts:Vec<Value>,pending:Vec<Value>,effects:usize,sequence:usize,drop_reply:bool,wrong_actor:bool,moved:bool,duplicate:bool,change_after_read:bool,bad_path:bool,requests:Vec<(String,String,Value)>}
struct Fixture {origin:ForgeOrigin,state:Arc<Mutex<State>>,stop:CancellationToken}
impl Drop for Fixture {fn drop(&mut self){self.stop.cancel();}}
impl Fixture {
    async fn start(github:bool)->Result<Self> {
        let listener=TcpListener::bind("127.0.0.1:0").await?;
        let base=format!("http://{}",listener.local_addr()?);
        let origin=ForgeOrigin{id:ForgeOriginId(base.clone()),provider:if github {ForgeKind::Github} else {ForgeKind::Gitlab},web_base:base.clone(),rest_base:format!("{base}/api/{}",if github {"v3"} else {"v4"}),graphql_base:github.then(||format!("{base}/api/graphql")),artifact_registry_base:None,ca_policy:None,revision:1};
        let state=Arc::new(Mutex::new(State::default()));let shared=state.clone();let stop=CancellationToken::new();let cancelled=stop.clone();
        tokio::spawn(async move {loop {
            let accepted=tokio::select!{_=cancelled.cancelled()=>return,result=listener.accept()=>result};
            let Ok((mut socket,_))=accepted else{return;};let state=shared.clone();let base=base.clone();
            tokio::spawn(async move {
                let mut bytes=Vec::new();let mut chunk=[0u8;4096];
                let end=loop {let n=socket.read(&mut chunk).await.unwrap_or(0);if n==0||bytes.len()>2*1024*1024{return;}bytes.extend_from_slice(&chunk[..n]);if let Some(end)=bytes.windows(4).position(|v|v==b"\r\n\r\n"){break end+4;}};
                let headers=String::from_utf8_lossy(&bytes[..end]).into_owned();
                let mut first=headers.lines().next().unwrap().split_ascii_whitespace();let method=first.next().unwrap();let path=first.next().unwrap();
                let header=|key:&str|headers.lines().filter_map(|v|v.split_once(':')).find(|(k,_)|k.eq_ignore_ascii_case(key)).map(|(_,v)|v.trim());
                assert_eq!(header("authorization"),Some("Bearer disposable-comments-token"));
                let length=header("content-length").and_then(|v|v.parse::<usize>().ok()).unwrap_or(0);if length>1024*1024{return;}
                while bytes.len()<end+length {let n=socket.read(&mut chunk).await.unwrap_or(0);if n==0{return;}bytes.extend_from_slice(&chunk[..n]);}
                let body=if length==0 {Value::Null} else {serde_json::from_slice(&bytes[end..end+length]).unwrap()};
                let (status,value,drop_reply)={let mut s=state.lock();s.requests.push((method.into(),path.into(),body.clone()));let before=s.effects;let (status,value)=route(&mut s,github,method,path,&body,&base);let drop_reply=s.effects>before&&s.drop_reply;if drop_reply{s.drop_reply=false;}(status,value,drop_reply)};
                if drop_reply{return;}
                let body=serde_json::to_vec(&value).unwrap();let header=format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
                let _=socket.write_all(header.as_bytes()).await;let _=socket.write_all(&body).await;
            });
        }});
        Ok(Self {origin,state,stop})
    }
    fn github(&self)->bool {self.origin.provider==ForgeKind::Github}
    fn client(&self)->Result<ForgeClient> {
        Ok(NativeTransport::new(TransportConfig {allow_loopback_http:true,mutation_spacing:Duration::ZERO,requests_per_window:10000,max_read_retries:0,..TransportConfig::default()})?.client(self.origin.clone(),None,ActorContext::Account {id:ForgeAccountId("019a12a0-0000-7000-8000-000000000181".into()),credential:BearerCredential::new("disposable-comments-token")?})?)
    }
    fn operation(&self,change:ForgeReviewCommentAction)->Result<ForgeMutationIdentity> {
        let github=self.github();let account=ForgeAccountId("019a12a0-0000-7000-8000-000000000181".into());
        let repository=if github {StableRepositoryId::Github {repository_id:"71".into(),node_id:"repo-node".into()}} else {StableRepositoryId::Gitlab {project_id:"71".into()}};
        let target=ForgeResourceHandle {origin:self.origin.id.clone(),account:account.clone(),repository:repository.clone(),kind:ForgeResourceKind::Review,resource:if github {ForgeResourceId::Github {id:"170".into(),node_id:Some("review-node".into()),number:Some("17".into())}} else {ForgeResourceId::Gitlab {id:"170".into(),number:Some("17".into())}},web_url:format!("{}/group/repo/{}",self.origin.web_base,if github {"pull/17"} else {"-/merge_requests/17"})};
        let payload=mutations::canonical_payload(ForgeMutationPayload::Review {action:ForgeReviewAction::Comment {change}})?;
        let mut state=self.state.lock();state.sequence+=1;let operation_id=format!("019a12a0-0000-7000-8000-{:012}",state.sequence);drop(state);
        Ok(ForgeMutationIdentity {operation_id,command_id:"comments-command".into(),subject:ForgeApprovalSubject::Thread {thread_id:"disposable-thread".into()},owner:ForgeMutationOwner::Rpc {session_id:"disposable-session".into()},actor:ForgeActingIdentity {origin:self.origin.id.clone(),account:account.clone(),user_id:"19".into(),login:"actor".into(),authorization_generation:1,binding_generation:Some(1)},context:ForgeCacheContext {repository:ForgeRepositoryRef {origin:self.origin.id.clone(),id:repository},account,authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None},target,payload_digest:mutations::payload_digest(&payload)?,payload,precondition:ForgeMutationPrecondition::Review {head_sha:HEAD.into(),base_sha:BASE.into(),updated_at:UPDATED.into()}})
    }
    fn position(&self)->ForgeReviewCommentPosition {
        if self.github() {ForgeReviewCommentPosition::Github {commit_id:HEAD.into(),path:"src/new.rs".into(),side:ForgeReviewCommentSide::Right,line:7,start_line:None,start_side:None}}
        else {ForgeReviewCommentPosition::Gitlab {base_sha:BASE.into(),start_sha:BASE.into(),head_sha:HEAD.into(),old_path:"src/old.rs".into(),new_path:"src/new.rs".into(),old_line:None,new_line:Some(7)}}
    }
    async fn list(&self,read:ForgeReviewCommentRead)->Result<Vec<ForgeReviewCommentEntry>> {
        let op=self.operation(ForgeReviewCommentAction::Create {body:"Read identity".into(),position:None})?;
        let data=reviews::read(&self.client()?,&op.context,&ForgeReviewRead::Comments {handle:op.target,read},&CancellationToken::new()).await?;
        let ForgeReviewData::Comments(data)=data else {panic!("comment data");};
        Ok(match data {ForgeReviewCommentData::Published(page)|ForgeReviewCommentData::DraftReviews(page)|ForgeReviewCommentData::DraftNotes(page)=>page.items})
    }
    async fn send(&self,change:ForgeReviewCommentAction,ack:bool)->Result<()> {
        let op=self.operation(change)?;let before=self.state.lock().effects;self.state.lock().drop_reply=true;
        let client=self.client()?;let prepared=mutations::prepare(&client,&op,&CancellationToken::new()).await?;
        assert!(mutations::dispatch(&client,prepared,&CancellationToken::new()).await.is_err());
        assert_eq!(self.state.lock().effects,before+1);
        let captured:ForgeMutationIdentity=serde_json::from_slice(&serde_json::to_vec(&op)?)?;
        for _ in 0..2 {
            let outcome=mutations::reconcile(&self.client()?,&captured,&CancellationToken::new()).await?;
            if ack {assert!(matches!(outcome,Reconciliation::Acknowledged(ForgeMutationEvidence::Review {..})),"{outcome:?}");}
            else {assert!(matches!(outcome,Reconciliation::Unknown(_)),"{outcome:?}");}
            assert_eq!(self.state.lock().effects,before+1,"recovery is read-only");
        }
        Ok(())
    }
}
fn actor(github:bool,id:u64)->Value {if github {json!({"id":id,"login":"actor"})} else {json!({"id":id,"username":"actor"})}}
fn note(s:&State,github:bool,body:&Value,pos:Value,review:Option<u64>)->Value {
    let mut value=json!({"id":300+s.effects,"node_id":format!("note-node-{}",s.effects),"body":body,"created_at":UPDATED,"updated_at":UPDATED,"system":false});
    value[if github {"user"} else {"author"}]=actor(github,19);
    if github {
        if let Some(pos)=pos.as_object() {for (key,field) in pos {value[key]=field.clone();}}
        if let Some(review)=review {value["pull_request_review_id"]=json!(review);}
    } else {value["position"]=pos;}
    value
}
fn route(s:&mut State,github:bool,method:&str,raw_path:&str,body:&Value,base:&str)->(u16,Value) {
    let path=raw_path.split('?').next().unwrap();
    if path.ends_with("/user") {return (200,actor(github,if s.wrong_actor {20} else {19}));}
    if path.ends_with("/repositories/71")||path.ends_with("/projects/71") {return (200,if github {json!({"id":71,"node_id":"repo-node","full_name":"group/repo","html_url":format!("{base}/group/repo"),"default_branch":"main","fork":false})} else {json!({"id":71,"path_with_namespace":"group/repo","web_url":format!("{base}/group/repo"),"default_branch":"main","permissions":{"project_access":{"access_level":30}}})});}
    let root=if github {"/pulls/17"} else {"/merge_requests/17"};
    let updated=s.updated_at.as_deref().unwrap_or(UPDATED);
    if path.ends_with(root) {let head=if s.moved {BASE} else {HEAD};return (200,if github {json!({"id":170,"node_id":"review-node","number":17,"title":"Review","body":"Description","state":"open","draft":false,"updated_at":updated,"user":actor(true,20),"head":{"sha":head,"ref":"topic"},"base":{"sha":BASE,"ref":"main","repo":{"id":71}},"requested_reviewers":[]})} else {json!({"id":170,"iid":17,"target_project_id":71,"title":"Review","description":"Description","state":"opened","draft":false,"updated_at":updated,"author":actor(false,20),"diff_refs":{"head_sha":head,"base_sha":BASE,"start_sha":BASE},"source_branch":"topic","target_branch":"main","reviewers":[]})});}
    if path.ends_with("/approvals") {return (200,json!({"user_can_approve":true,"user_has_approved":false,"approved_by":[]}));}
    if path.ends_with("/files")||path.ends_with("/diffs") {return (200,if github {json!([{"filename":if s.bad_path {"other.rs"} else {"src/new.rs"},"previous_filename":"src/old.rs","status":"renamed","patch":"@@ -7 +7 @@\n-old\n+new"}])} else {json!([{"old_path":"src/old.rs","new_path":if s.bad_path {"other.rs"} else {"src/new.rs"},"diff":"@@ -7 +7 @@\n-old\n+new"}])});}
    if path.ends_with("/graphql") {
        if body["query"].as_str().unwrap().starts_with("query") {return (200,json!({"data":{"node":{"id":"review-node","viewerCanUpdate":true}}}));}
        assert!(body["query"].as_str().unwrap().contains("addPullRequestReviewThread"));
        let fields=&body["variables"]["input"];assert_eq!(fields["pullRequestReviewId"],"pending-node");assert_eq!(fields["path"],"src/new.rs");assert_eq!(fields["side"],"RIGHT");assert_eq!(fields["line"],7);
        s.effects+=1;let mut value=note(s,true,&fields["body"],json!({"path":fields["path"],"side":fields["side"],"line":fields["line"],"commit_id":HEAD}),Some(501));value["start_line"]=fields["startLine"].clone();value["start_side"]=fields["startSide"].clone();s.drafts.push(value);
        return (200,json!({"data":{"addPullRequestReviewThread":{"thread":{"id":"thread-node","comments":{"nodes":[{"databaseId":300+s.effects}]}}}}}));
    }
    let tail=path.split(root).nth(1);
    if github && path.ends_with("/reviews") {
        if method=="POST" {assert_eq!(body["commit_id"],HEAD);assert!(body.get("event").is_none());s.effects+=1;s.pending.push(json!({"id":501,"node_id":"pending-node","user":actor(true,19),"body":body["body"],"commit_id":HEAD,"state":"PENDING"}));}
        return (200,json!(s.pending));
    }
    if github && tail.is_some_and(|v|v.starts_with("/reviews/")) {
        let fields=tail.unwrap().split('/').collect::<Vec<_>>();let id=fields[2].parse::<u64>().unwrap();
        if fields.get(3)==Some(&"comments") {return (200,json!(s.drafts.iter().filter(|v|v["pull_request_review_id"].as_u64()==Some(id)).cloned().collect::<Vec<_>>()));}
        let Some(index)=s.pending.iter().position(|v|v["id"].as_u64()==Some(id)) else {return (404,json!({}));};
        if method!="GET" {s.effects+=1;}
        if fields.get(3)==Some(&"events") {assert_eq!(method,"POST");s.pending[index]["body"]=body["body"].clone();s.pending[index]["state"]=json!(match body["event"].as_str().unwrap() {"APPROVE"=>"APPROVED","REQUEST_CHANGES"=>"CHANGES_REQUESTED",_=>"COMMENTED"});s.notes.extend(std::mem::take(&mut s.drafts));}
        else if method=="PUT" {s.pending[index]["body"]=body["body"].clone();}
        else if method=="DELETE" {s.pending.remove(index);s.drafts.clear();return (200,json!({}));}
        return (200,s.pending[index].clone());
    }
    if !github && path.ends_with("/draft_notes/bulk_publish") {
        assert_eq!(method,"POST");s.effects+=1;for draft in std::mem::take(&mut s.drafts) {let mut value=note(s,false,&draft["note"],draft["position"].clone(),None);value["id"]=json!(draft["id"].as_u64().unwrap()+1000);s.notes.push(value);}return (200,json!({}));
    }
    if !github && tail.is_some_and(|v|v.starts_with("/draft_notes/")) {
        let fields=tail.unwrap().split('/').collect::<Vec<_>>();let id=fields[2].parse::<u64>().unwrap();let Some(index)=s.drafts.iter().position(|v|v["id"].as_u64()==Some(id)) else {return (404,json!({}));};
        if method!="GET" {s.effects+=1;}
        if fields.get(3)==Some(&"publish") {assert_eq!(method,"PUT");let draft=s.drafts.remove(index);let value=note(s,false,&draft["note"],draft["position"].clone(),None);s.notes.push(value);return (200,json!({}));}
        if method=="PUT" {s.drafts[index]["note"]=body["note"].clone();}
        if method=="DELETE" {s.drafts.remove(index);return (200,json!({}));}
        return (200,s.drafts[index].clone());
    }
    if !github && path.ends_with("/draft_notes") {
        if method=="POST" {s.effects+=1;s.drafts.push(json!({"id":300+s.effects,"author_id":19,"merge_request_id":170,"note":body["note"],"position":body["position"]}));}
        return (200,json!(s.drafts));
    }
    if method=="POST"&&(path.ends_with("/comments")||path.ends_with("/notes")||path.ends_with("/discussions")) {
        s.effects+=1;let pos=if github {if body["path"].is_null() {Value::Null} else {let mut value=body.clone();value.as_object_mut().unwrap().remove("body");value}} else {body["position"].clone()};
        let value=note(s,github,&body["body"],pos,None);s.notes.push(value.clone());return (201,value);
    }
    if method=="PATCH"||method=="PUT"||method=="DELETE" {
        let id=path.rsplit('/').next().unwrap().parse::<u64>().unwrap();s.effects+=1;
        let values=if s.drafts.iter().any(|v|v["id"].as_u64()==Some(id)) {&mut s.drafts} else {&mut s.notes};
        let Some(index)=values.iter().position(|v|v["id"].as_u64()==Some(id)) else {return (404,json!({}));};
        if method=="DELETE" {values.remove(index);return (200,json!({}));}
        values[index]["body"]=body["body"].clone();return (200,values[index].clone());
    }
    if !github && method=="GET" && path.ends_with("/discussions") {
        let mut values=s.notes.iter().filter(|value|!value["position"].is_null()).cloned().map(|value|json!({"id":format!("discussion-{}",value["id"]),"notes":[value]})).collect::<Vec<_>>();
        if s.duplicate {values.extend(values.clone());}if s.change_after_read {s.moved=true;}
        return (200,json!(values));
    }
    if method=="GET"&&(path.ends_with("/comments")||path.ends_with("/notes")) {
        let mut values=s.notes.iter().filter(|v|!github||(path.contains("/issues/")==v["path"].is_null())).cloned().collect::<Vec<_>>();
        if s.duplicate {values.extend(values.clone());}if s.change_after_read {s.moved=true;}
        return (200,json!(values));
    }
    (404,json!({"message":"unknown comments fixture endpoint"}))
}

#[tokio::test]
async fn published_comment_create_edit_delete_for_both_providers_recovers_without_resending()->Result<()> {
    for github in [true,false] {for inline in [false,true] {
        let fixture=Fixture::start(github).await?;let position=inline.then(||fixture.position());
        fixture.send(ForgeReviewCommentAction::Create {body:"First comment".into(),position:position.clone()},true).await?;
        let kind=if inline {ForgeReviewCommentKind::Inline} else {ForgeReviewCommentKind::TopLevel};
        let reference=fixture.list(ForgeReviewCommentRead::Published {kind,page:1}).await?.remove(0).reference;
        assert_eq!(reference.expected_position,position);
        fixture.send(ForgeReviewCommentAction::Edit {comment:reference,body:"Edited comment".into()},true).await?;
        let reference=fixture.list(ForgeReviewCommentRead::Published {kind,page:1}).await?.remove(0).reference;
        fixture.send(ForgeReviewCommentAction::Delete {comment:reference},false).await?;
        assert!(fixture.list(ForgeReviewCommentRead::Published {kind,page:1}).await?.is_empty());
    }}
    Ok(())
}
#[tokio::test]
async fn github_pending_review_and_note_crud_and_publish_are_native_single_send()->Result<()> {
    let fixture=Fixture::start(true).await?;
    fixture.send(ForgeReviewCommentAction::CreateDraftReview {body:"Pending feedback".into()},true).await?;
    let review=fixture.list(ForgeReviewCommentRead::DraftReviews {page:1}).await?.remove(0).reference;
    fixture.send(ForgeReviewCommentAction::EditDraftReview {review,body:"Revised pending feedback".into()},true).await?;
    let review=fixture.list(ForgeReviewCommentRead::DraftReviews {page:1}).await?.remove(0).reference;
    fixture.send(ForgeReviewCommentAction::CreateDraftNote {review:Some(review.clone()),body:"Pending inline note".into(),position:Some(fixture.position())},true).await?;
    let note=fixture.list(ForgeReviewCommentRead::DraftNotes {review:Some(review.clone()),page:1}).await?.remove(0).reference;
    fixture.send(ForgeReviewCommentAction::EditDraftNote {note,body:"Revised pending note".into()},true).await?;
    let note=fixture.list(ForgeReviewCommentRead::DraftNotes {review:Some(review.clone()),page:1}).await?.remove(0).reference;
    fixture.send(ForgeReviewCommentAction::DeleteDraftNote {note},false).await?;
    fixture.send(ForgeReviewCommentAction::PublishDraftReview {review,event:GithubReviewEvent::Comment,body:"Published feedback".into()},true).await?;
    let fixture=Fixture::start(true).await?;
    fixture.send(ForgeReviewCommentAction::CreateDraftReview {body:"Discard me".into()},true).await?;
    let review=fixture.list(ForgeReviewCommentRead::DraftReviews {page:1}).await?.remove(0).reference;
    fixture.send(ForgeReviewCommentAction::DeleteDraftReview {review},false).await?;
    Ok(())
}
#[tokio::test]
async fn gitlab_draft_note_crud_individual_and_exact_bulk_publish()->Result<()> {
    for inline in [false,true] {
        let fixture=Fixture::start(false).await?;
        fixture.send(ForgeReviewCommentAction::CreateDraftNote {review:None,body:"Draft note".into(),position:inline.then(||fixture.position())},true).await?;
        let note=fixture.list(ForgeReviewCommentRead::DraftNotes {review:None,page:1}).await?.remove(0).reference;
        fixture.send(ForgeReviewCommentAction::EditDraftNote {note,body:"Edited draft".into()},true).await?;
        let note=fixture.list(ForgeReviewCommentRead::DraftNotes {review:None,page:1}).await?.remove(0).reference;
        fixture.send(ForgeReviewCommentAction::PublishDraftNote {note},true).await?;
        fixture.send(ForgeReviewCommentAction::CreateDraftNote {review:None,body:"Delete draft".into(),position:None},true).await?;
        let note=fixture.list(ForgeReviewCommentRead::DraftNotes {review:None,page:1}).await?.remove(0).reference;
        fixture.send(ForgeReviewCommentAction::DeleteDraftNote {note},false).await?;
    }
    let fixture=Fixture::start(false).await?;
    for inline in [false,true] {fixture.send(ForgeReviewCommentAction::CreateDraftNote {review:None,body:format!("Bulk draft {inline}"),position:inline.then(||fixture.position())},true).await?;}
    let notes=fixture.list(ForgeReviewCommentRead::DraftNotes {review:None,page:1}).await?.into_iter().map(|value|value.reference).collect();
    fixture.send(ForgeReviewCommentAction::PublishDrafts {notes},true).await?;
    Ok(())
}
#[tokio::test]
async fn ownership_stale_text_stale_positions_and_actor_changes_never_send()->Result<()> {
    for github in [true,false] {
        let fixture=Fixture::start(github).await?;
        fixture.send(ForgeReviewCommentAction::Create {body:"Own comment".into(),position:None},true).await?;
        let reference=fixture.list(ForgeReviewCommentRead::Published {kind:ForgeReviewCommentKind::TopLevel,page:1}).await?.remove(0).reference;
        let effects=fixture.state.lock().effects;
        fixture.state.lock().notes[0][if github {"user"} else {"author"}]=actor(github,20);
        for change in [ForgeReviewCommentAction::Edit {comment:reference.clone(),body:"No unauthorized edit".into()},ForgeReviewCommentAction::Delete {comment:reference.clone()}] {
            let op=fixture.operation(change)?;assert!(matches!(mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
        }
        fixture.state.lock().notes[0][if github {"user"} else {"author"}]=actor(github,19);
        fixture.state.lock().notes[0]["body"]=json!("Changed elsewhere");
        let op=fixture.operation(ForgeReviewCommentAction::Edit {comment:reference,body:"No stale edit".into()})?;
        assert!(matches!(mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
        let mut position=fixture.position();match &mut position {ForgeReviewCommentPosition::Github {commit_id,..}=>*commit_id=BASE.into(),ForgeReviewCommentPosition::Gitlab {start_sha,..}=>*start_sha=HEAD.into()};
        let op=fixture.operation(ForgeReviewCommentAction::Create {body:"No stale line".into(),position:Some(position)})?;
        assert!(matches!(mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
        fixture.state.lock().bad_path=true;
        let op=fixture.operation(ForgeReviewCommentAction::Create {body:"No stale path".into(),position:Some(fixture.position())})?;
        assert!(matches!(mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
        fixture.state.lock().bad_path=false;fixture.state.lock().wrong_actor=true;
        let op=fixture.operation(ForgeReviewCommentAction::Create {body:"No other account".into(),position:None})?;
        assert!(matches!(mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
        assert_eq!(fixture.state.lock().effects,effects);
    }
    Ok(())
}
#[tokio::test]
async fn duplicate_or_edited_markers_and_revision_races_never_acknowledge_or_replay()->Result<()> {
    for github in [true,false] {
        let fixture=Fixture::start(github).await?;let op=fixture.operation(ForgeReviewCommentAction::Create {body:"Exactly once".into(),position:None})?;
        assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
        let prepared=mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await?;mutations::dispatch(&fixture.client()?,prepared,&CancellationToken::new()).await?;
        fixture.state.lock().duplicate=true;
        assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
        fixture.state.lock().duplicate=false;fixture.state.lock().change_after_read=true;
        assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&CancellationToken::new()).await?,Reconciliation::Acknowledged(_)),"a push does not invalidate exact top-level comment evidence");
        fixture.state.lock().moved=false;fixture.state.lock().change_after_read=false;fixture.state.lock().notes[0]["body"]=json!("Marker removed");
        assert!(matches!(mutations::reconcile(&fixture.client()?,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
        assert_eq!(fixture.state.lock().effects,1);
    }
    Ok(())
}
#[tokio::test]
async fn bulk_publish_rejects_unobserved_drafts_and_pending_reviews_reject_other_authors()->Result<()> {
    let fixture=Fixture::start(false).await?;
    fixture.send(ForgeReviewCommentAction::CreateDraftNote {review:None,body:"Observed".into(),position:None},true).await?;
    let notes=fixture.list(ForgeReviewCommentRead::DraftNotes {review:None,page:1}).await?.into_iter().map(|value|value.reference).collect();
    fixture.send(ForgeReviewCommentAction::CreateDraftNote {review:None,body:"Unobserved".into(),position:None},true).await?;
    let before=fixture.state.lock().effects;let op=fixture.operation(ForgeReviewCommentAction::PublishDrafts {notes})?;
    assert!(matches!(mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));assert_eq!(fixture.state.lock().effects,before);
    let fixture=Fixture::start(true).await?;
    fixture.send(ForgeReviewCommentAction::CreateDraftReview {body:"Actor pending review".into()},true).await?;
    let review=fixture.list(ForgeReviewCommentRead::DraftReviews {page:1}).await?.remove(0).reference;
    fixture.state.lock().pending[0]["user"]=actor(true,20);
    let op=fixture.operation(ForgeReviewCommentAction::CreateDraftNote {review:Some(review),body:"No foreign draft".into(),position:Some(fixture.position())})?;
    assert!(matches!(mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await,Err(ForgeError::NotFound(_))));assert_eq!(fixture.state.lock().effects,1);
    Ok(())
}

#[tokio::test]
async fn native_draft_ownership_null_positions_and_duplicate_pending_admission()->Result<()> {
    let fixture=Fixture::start(false).await?;
    fixture.send(ForgeReviewCommentAction::CreateDraftNote {review:None,body:"Private draft".into(),position:None},true).await?;
    fixture.state.lock().drafts[0]["position"]=json!({"base_sha":null,"start_sha":null,"head_sha":null,"old_path":null,"new_path":null,"old_line":null,"new_line":null,"position_type":"text"});
    let note=fixture.list(ForgeReviewCommentRead::DraftNotes {review:None,page:1}).await?.remove(0).reference;
    assert!(note.expected_position.is_none());
    fixture.state.lock().drafts[0]["author_id"]=json!(20);
    for change in [ForgeReviewCommentAction::EditDraftNote {note:note.clone(),body:"Forbidden edit".into()},ForgeReviewCommentAction::DeleteDraftNote {note:note.clone()},ForgeReviewCommentAction::PublishDraftNote {note}] {
        let op=fixture.operation(change)?;
        assert!(matches!(mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
    }
    assert_eq!(fixture.state.lock().effects,1);
    let fixture=Fixture::start(true).await?;
    fixture.send(ForgeReviewCommentAction::CreateDraftReview {body:"Existing pending review".into()},true).await?;
    let op=fixture.operation(ForgeReviewCommentAction::CreateDraftReview {body:"No duplicate pending review".into()})?;
    assert!(matches!(mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    assert_eq!(fixture.state.lock().effects,1);
    for read in [ForgeReviewCommentRead::Published {kind:ForgeReviewCommentKind::TopLevel,page:0},ForgeReviewCommentRead::DraftReviews {page:21}] {
        assert!(fixture.list(read).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn github_multiline_native_side_identity_is_not_retargeted()->Result<()> {
    let fixture=Fixture::start(true).await?;
    let position=ForgeReviewCommentPosition::Github {commit_id:HEAD.into(),path:"src/new.rs".into(),side:ForgeReviewCommentSide::Right,line:7,start_line:Some(7),start_side:Some(ForgeReviewCommentSide::Left)};
    fixture.send(ForgeReviewCommentAction::Create {body:"Cross-side range".into(),position:Some(position.clone())},true).await?;
    let observed=fixture.list(ForgeReviewCommentRead::Published {kind:ForgeReviewCommentKind::Inline,page:1}).await?.remove(0);
    assert_eq!(observed.position,Some(position));
    Ok(())
}

#[test]
fn published_comment_collection_and_native_kind_roundtrip_independently()->Result<()> {
    let read=ForgeReviewCommentRead::Published{kind:ForgeReviewCommentKind::Inline,page:1};
    let value=serde_json::to_value(&read)?;
    assert_eq!(value,json!({"collection":"published","kind":"inline","page":1}));
    assert_eq!(serde_json::from_value::<ForgeReviewCommentRead>(value)?,read);
    Ok(())
}

#[tokio::test]
async fn feedback_reads_ignore_mr_timestamp_but_owned_writes_pin_comment_timestamp()->Result<()> {
    for github in [true,false] {
        for inline in [false,true] {
            let fixture=Fixture::start(github).await?;
            fixture.send(ForgeReviewCommentAction::Create{body:"Timestamp identity".into(),position:inline.then(||fixture.position())},true).await?;
            let kind=if inline{ForgeReviewCommentKind::Inline}else{ForgeReviewCommentKind::TopLevel};
            let reference=fixture.list(ForgeReviewCommentRead::Published{kind,page:1}).await?.remove(0).reference;
            let mut op=fixture.operation(ForgeReviewCommentAction::Delete{comment:reference.clone()})?;
            let client=fixture.client()?;let cancel=CancellationToken::new();
            // Reads name the review, not its activity timestamp.
            let read=ForgeReviewRead::Comments{handle:op.target.clone(),read:ForgeReviewCommentRead::Published{kind,page:1}};
            assert!(matches!(reviews::read(&client,&op.context,&read,&cancel).await?,ForgeReviewData::Comments(_)));
            for timestamp in ["2026-10-12T14:00:00+02:00","2026-10-12T14:00:00.000000001+02:00"] {
                let mut comment=reference.clone();comment.expected_updated_at=Some(timestamp.into());
                for change in [ForgeReviewCommentAction::Edit{comment:comment.clone(),body:"Changed text".into()},ForgeReviewCommentAction::Delete{comment:comment.clone()}] {
                    op=fixture.operation(change)?;
                    let ForgeMutationPrecondition::Review{updated_at,..}=&mut op.precondition else{panic!("review precondition");};
                    *updated_at="2026-10-12T14:00:00+02:00".into();
                    let result=mutations::prepare(&client,&op,&cancel).await;
                    if timestamp.contains(".000000001"){assert!(matches!(result,Err(ForgeError::Conflict(_))));}else{result?;}
                }
            }
            assert_eq!(fixture.state.lock().effects,1,"admission and reads do not dispatch");
        }
    }
    Ok(())
}

#[tokio::test]
async fn owned_draft_and_exact_bulk_publication_compare_timestamp_instants()->Result<()> {
    for github in [true,false] {
        let fixture=Fixture::start(github).await?;
        let create=if github{ForgeReviewCommentAction::CreateDraftReview{body:"Pending identity".into()}}else{ForgeReviewCommentAction::CreateDraftNote{review:None,body:"Pending identity".into(),position:None}};
        fixture.send(create,true).await?;
        {let mut state=fixture.state.lock();let value=if github{&mut state.pending[0]}else{&mut state.drafts[0]};value["updated_at"]=json!(UPDATED);}
        let read=if github{ForgeReviewCommentRead::DraftReviews{page:1}}else{ForgeReviewCommentRead::DraftNotes{review:None,page:1}};
        let reference=fixture.list(read).await?.remove(0).reference;
        for timestamp in ["2026-10-12T14:00:00+02:00","2026-10-12T14:00:00.000000001+02:00"] {
            let mut reference=reference.clone();reference.expected_updated_at=Some(timestamp.into());
            let changes=if github{vec![
                ForgeReviewCommentAction::EditDraftReview{review:reference.clone(),body:"Edited pending".into()},
                ForgeReviewCommentAction::DeleteDraftReview{review:reference.clone()},
                ForgeReviewCommentAction::PublishDraftReview{review:reference,event:GithubReviewEvent::Comment,body:"Published pending".into()},
            ]}else{vec![
                ForgeReviewCommentAction::EditDraftNote{note:reference.clone(),body:"Edited pending".into()},
                ForgeReviewCommentAction::DeleteDraftNote{note:reference.clone()},
                ForgeReviewCommentAction::PublishDraftNote{note:reference.clone()},
                ForgeReviewCommentAction::PublishDrafts{notes:vec![reference]},
            ]};
            for change in changes {
                let op=fixture.operation(change)?;
                let result=mutations::prepare(&fixture.client()?,&op,&CancellationToken::new()).await;
                if timestamp.contains(".000000001"){assert!(matches!(result,Err(ForgeError::Conflict(_))));}else{result?;}
            }
        }
        assert_eq!(fixture.state.lock().effects,1);
    }
    Ok(())
}

#[tokio::test]
async fn comments_ignore_mr_activity_but_inline_positions_remain_exact()->Result<()> {
    for github in [false,true] {
        let fixture=Fixture::start(github).await?;let client=fixture.client()?;let cancel=CancellationToken::new();
        fixture.state.lock().updated_at=Some("2026-10-12T12:05:00Z".into());
        for position in [None,Some(fixture.position())] {
            let op=fixture.operation(ForgeReviewCommentAction::Create{body:"Feedback after CI/approval activity".into(),position})?;
            mutations::dispatch(&client,mutations::prepare(&client,&op,&cancel).await?,&cancel).await?;
            assert!(matches!(mutations::reconcile(&client,&op,&cancel).await?,Reconciliation::Acknowledged(_)));
        }
        fixture.state.lock().moved=true;
        let top=fixture.operation(ForgeReviewCommentAction::Create{body:"Still the same review".into(),position:None})?;
        mutations::dispatch(&client,mutations::prepare(&client,&top,&cancel).await?,&cancel).await?;
        fixture.list(ForgeReviewCommentRead::Published{kind:ForgeReviewCommentKind::TopLevel,page:1}).await?;
        let inline=fixture.operation(ForgeReviewCommentAction::Create{body:"Stale position".into(),position:Some(fixture.position())})?;
        assert!(matches!(mutations::prepare(&client,&inline,&cancel).await,Err(ForgeError::Conflict(_))));
        assert_eq!(fixture.state.lock().effects,3);
    }
    Ok(())
}
