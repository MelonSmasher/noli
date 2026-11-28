#![allow(clippy::unwrap_used,clippy::expect_used)]
use crate::{ForgeError,github_issue_fields,transport::{ApiRequest,ApiResponse,ForgeRequester}};
use noli_ui_api::*;
use serde_json::{Value,json};
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;
#[derive(Default)]
struct State {issue_type:Option<String>,parent:Option<String>,child:bool,dependency:bool,project:bool,effects:usize,pages:usize,denied:bool,stale:bool,truncate:bool,requests:Vec<Value>}
struct Fixture {origin:ForgeOrigin,state:Mutex<State>}
impl ForgeRequester for Fixture {
    fn origin(&self)->&ForgeOrigin {&self.origin}
    async fn request(&self,request:ApiRequest,_:&CancellationToken)->Result<ApiResponse,ForgeError> {
        let body:Value=serde_json::from_slice(request.body().unwrap()).unwrap();
        let document=body["query"].as_str().unwrap();let variables=&body["variables"];
        let mut state=self.state.lock();state.requests.push(body.clone());
        let response=if document.contains("query NoliGithubIssueFields") {
            json!({"data":{"node":{"__typename":"Issue","id":variables["id"],"databaseId":if variables["id"]=="review-node" {170} else {180},"updatedAt":if state.stale {"changed"} else {"2026-10-11T12:00:00Z"},"viewerCanUpdate":!state.denied,"repository":{"databaseId":71},"issueType":state.issue_type.as_ref().map(|id|json!({"id":id})),"parent":state.parent.as_ref().map(|id|json!({"id":id}))}}})
        } else if document.contains("query NoliGithubIssueTypes") {
            state.pages+=1;
            let next=variables["after"].is_null();
            json!({"data":{"node":{"id":"repo-node","issueTypes":{"nodes":[{"id":if next {"IT_1"} else {"IT_2"},"name":if next {"Bug"} else {"Task"}}],"pageInfo":{"hasNextPage":next,"endCursor":if next {Some("next")} else {None}}}}}})
        } else if document.contains("query NoliGithubIssueCollection") {
            state.pages+=1;
            let field=if document.contains("projectItems(") {"projectItems"} else if document.contains("subIssues(") {"subIssues"} else if document.contains("blockedBy(") {"blockedBy"} else {"blocking"};
            let first=variables["after"].is_null();
            let exists=match field {"projectItems"=>state.project,"subIssues"=>state.child,_=>state.dependency};
            let nodes=if first {vec![if field=="projectItems" {json!({"id":"other-item","project":{"id":"OTHER"}})} else {json!({"id":"OTHER"})}]} else if exists {vec![if field=="projectItems" {json!({"id":"ITEM","project":{"id":"PROJECT"}})} else {json!({"id":"child-node"})}]} else {vec![]};
            json!({"data":{"node":{"__typename":"Issue","id":variables["id"],field:{"nodes":nodes,"pageInfo":{"hasNextPage":first||state.truncate,"endCursor":"next"}}}}})
        } else if document.contains("query NoliGithubIssueProject") {
            json!({"data":{"node":{"__typename":"ProjectV2","id":"PROJECT","viewerCanUpdate":!state.denied}}})
        } else if request.is_mutation() {
            if state.denied {return Err(ForgeError::PermissionDenied("Fixture denies mutation".into()));}
            let input=&variables["input"];
            if document.contains("updateIssueIssueType(") {state.issue_type=input["issueTypeId"].as_str().map(Into::into);}
            else if document.contains("addSubIssue(") {if input["subIssueId"]=="review-node" {state.parent=input["issueId"].as_str().map(Into::into);} else {state.child=true;}}
            else if document.contains("removeSubIssue(") {if input["subIssueId"]=="review-node" {state.parent=None;} else {state.child=false;}}
            else if document.contains("addBlockedBy(") {state.dependency=true;}
            else if document.contains("removeBlockedBy(") {state.dependency=false;}
            else if document.contains("addProjectV2ItemById(") {state.project=true;}
            else if document.contains("deleteProjectV2Item(") {assert_eq!(input["itemId"],"ITEM");state.project=false;}
            else {panic!("Unexpected mutation: {document}");}
            state.effects+=1;json!({"data":{"mutation":{"__typename":"Payload"}}})
        } else {panic!("Unexpected request: {document}");};
        Ok(ApiResponse {status:200,headers:Default::default(),body:crate::transport::ApiBody::Bytes(serde_json::to_vec(&response).unwrap()),validators:Default::default(),truncation:None})
    }
}
fn operation(native:&Fixture,change:ForgeGithubIssueMutation)->Result<ForgeMutationIdentity,ForgeError> {
    let origin=&native.origin;
    let repository=StableRepositoryId::Github {repository_id:"71".into(),node_id:"repo-node".into()};
    let account=ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into());
    let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:repository.clone()},account:account.clone(),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
    let target=crate::resources::resource_handle(origin,&account,&repository,ForgeResourceKind::Issue,ForgeResourceId::Github {id:"170".into(),node_id:Some("review-node".into()),number:Some("17".into())},format!("{}/group/repo/issues/17",origin.web_base))?;
    let actor=ForgeActingIdentity {account,origin:origin.id.clone(),user_id:"7".into(),login:"actor".into(),authorization_generation:1,binding_generation:Some(1)};
    let payload=ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Github {mutation:change}};
    Ok(ForgeMutationIdentity {operation_id:"019a12a0-0000-7000-8000-000000000002".into(),command_id:"command".into(),context,actor,target,payload_digest:crate::mutations::payload_digest(&payload)?,payload,precondition:ForgeMutationPrecondition::UpdatedAt {value:"2026-10-11T12:00:00Z".into()},owner:ForgeMutationOwner::Native {binding_id:"binding".into(),native_session_id:"session".into(),process_generation:1,requester:None},subject:ForgeApprovalSubject::Thread {thread_id:"thread".into()}})
}
fn peer(op:&ForgeMutationIdentity)->ForgeResourceHandle {
    let mut peer=op.target.clone();peer.resource=ForgeResourceId::Github {id:"180".into(),node_id:Some("child-node".into()),number:Some("18".into())};peer.web_url=peer.web_url.replace("/17","/18");peer
}
#[tokio::test]
async fn every_github_issue_field_mutation_uses_native_identity_and_reconciles() -> Result<(),ForgeError> {
    let client=Fixture {origin:crate::origins::default_origin(ForgeKind::Github,"https://github.com")?,state:Mutex::default()};let cancel=CancellationToken::new();
    let seed=operation(&client,ForgeGithubIssueMutation::IssueType {issue_type:None,expected_type:None})?;let child=peer(&seed);
    let cases=[
        ForgeGithubIssueMutation::IssueType {issue_type:Some("IT_2".into()),expected_type:None},
        ForgeGithubIssueMutation::IssueType {issue_type:None,expected_type:Some("IT_2".into())},
        ForgeGithubIssueMutation::Parent {parent:Some(child.clone()),expected_parent:None},
        ForgeGithubIssueMutation::Parent {parent:None,expected_parent:Some(child.clone())},
        ForgeGithubIssueMutation::SubIssue {child:child.clone(),present:true,expected_present:false},
        ForgeGithubIssueMutation::SubIssue {child:child.clone(),present:false,expected_present:true},
        ForgeGithubIssueMutation::Dependency {issue:child.clone(),direction:ForgeGithubDependencyDirection::BlockedBy,present:true,expected_present:false},
        ForgeGithubIssueMutation::Dependency {issue:child.clone(),direction:ForgeGithubDependencyDirection::BlockedBy,present:false,expected_present:true},
        ForgeGithubIssueMutation::Dependency {issue:child.clone(),direction:ForgeGithubDependencyDirection::Blocking,present:true,expected_present:false},
        ForgeGithubIssueMutation::Dependency {issue:child,direction:ForgeGithubDependencyDirection::Blocking,present:false,expected_present:true},
        ForgeGithubIssueMutation::Project {project_id:"PROJECT".into(),present:true,expected_present:false},
        ForgeGithubIssueMutation::Project {project_id:"PROJECT".into(),present:false,expected_present:true},
    ];
    for (index,change) in cases.into_iter().enumerate() {
        let op=operation(&client,change.clone())?;
        let request=github_issue_fields::prepare(&client,&op,&change,&cancel).await?;
        assert_eq!(client.state.lock().effects,index,"Preparing is read-only");
        client.request(request,&cancel).await?;
        assert!(github_issue_fields::reconcile(&client,&op,&change,&cancel).await?);
        assert_eq!(client.state.lock().effects,index+1,"Reconciliation never resends");
    }
    assert!(client.state.lock().pages>10,"Relationships and available issue types are paginated");
    let requests=&client.state.lock().requests;
    assert!(requests.iter().any(|request|request["variables"]["input"]["issueId"]=="child-node"&&request["variables"]["input"]["blockingIssueId"]=="review-node"),"Blocking reverses the mutation direction");
    Ok(())
}
#[tokio::test]
async fn github_field_conflicts_permissions_and_truncated_pages_never_mutate() -> Result<(),ForgeError> {
    let client=Fixture {origin:crate::origins::default_origin(ForgeKind::Github,"https://github.com")?,state:Mutex::default()};let cancel=CancellationToken::new();
    let change=ForgeGithubIssueMutation::Project {project_id:"PROJECT".into(),present:true,expected_present:false};let op=operation(&client,change.clone())?;
    client.state.lock().denied=true;
    assert!(matches!(github_issue_fields::prepare(&client,&op,&change,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    client.state.lock().denied=false;client.state.lock().stale=true;
    assert!(matches!(github_issue_fields::prepare(&client,&op,&change,&cancel).await,Err(ForgeError::Conflict(_))));
    client.state.lock().stale=false;client.state.lock().project=true;
    assert!(matches!(github_issue_fields::prepare(&client,&op,&change,&cancel).await,Err(ForgeError::Conflict(_))));
    client.state.lock().project=false;client.state.lock().truncate=true;
    assert!(github_issue_fields::prepare(&client,&op,&change,&cancel).await.is_err());
    assert_eq!(client.state.lock().effects,0);
    Ok(())
}
