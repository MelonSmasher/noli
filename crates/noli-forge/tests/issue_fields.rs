#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Native request/observation fixtures. Mutation fingerprints assert the exact method, path and body.
use std::collections::VecDeque;
use noli_forge::{ForgeError, forge_issues, gitlab_issues, issue_attachments, issue_writes, mutations::{self,Reconciliation}, origins::default_origin, transport::{ApiRequest,ApiResponse,ApiBody,ForgeRequester,MutationMethod,NativeAccountEvidence,Validators}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value,json};
use sha2::{Digest,Sha256};
use tokio_util::sync::CancellationToken;
type Result<T,E = ForgeError> = std::result::Result<T,E>;
struct Fixture {origin:ForgeOrigin,responses:Mutex<VecDeque<Result<ApiResponse>>>,requests:Mutex<Vec<ApiRequest>>,account:Option<NativeForgeAccount>}
impl ForgeRequester for Fixture {
    fn origin(&self)->&ForgeOrigin {&self.origin}
    fn native_account_evidence(&self,_:&ForgeCacheContext)->Result<Option<NativeAccountEvidence<'_>>> {Ok(self.account.as_ref().map(NativeAccountEvidence::Verified))}
    async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse> {
        if cancel.is_cancelled() {return Err(ForgeError::Cancelled("Fixture cancelled.".into()));}
        self.requests.lock().push(request);
        self.responses.lock().pop_front().expect("unexpected native request")
    }
}
fn response(value:Value)->Result<ApiResponse> {Ok(ApiResponse {status:200,headers:Default::default(),body:ApiBody::Bytes(serde_json::to_vec(&value).unwrap()),validators:Validators::default(),truncation:None})}
fn repository(provider:ForgeKind)->Value {if provider == ForgeKind::Gitlab {json!({"id":17,"path_with_namespace":"team/repo","web_url":"https://gitlab.fixture.invalid/team/repo"})} else {json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":"https://github.com/team/repo"})}}
fn issue(incident:bool)->Value {json!({"id":71,"iid":3,"project_id":17,"issue_type":if incident {"incident"} else {"issue"},"title":"Incident","description":"Before","web_url":"https://gitlab.fixture.invalid/team/repo/-/issues/3","updated_at":"2026-10-17T00:00:00Z","created_at":"2026-10-17T00:00:00Z","state":"opened","labels":[],"assignees":[],"milestone":null,"author":{"id":7,"username":"actor"},"confidential":false,"due_date":null,"weight":null,"time_stats":{"time_estimate":0,"total_time_spent":0}})}
fn fixture(provider:ForgeKind,values:Vec<Result<ApiResponse>>)->(Fixture,ForgeMutationIdentity) {
    let origin=default_origin(provider,if provider == ForgeKind::Github {"https://github.com"} else {"https://gitlab.fixture.invalid"}).unwrap();
    let repository=if provider == ForgeKind::Github {StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}} else {StableRepositoryId::Gitlab {project_id:"17".into()}};
    let account=ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into());
    let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:repository.clone()},account:account.clone(),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
    let target=noli_forge::resources::resource_handle(&origin,&account,&repository,ForgeResourceKind::Issue,if provider == ForgeKind::Gitlab {ForgeResourceId::Gitlab {id:"71".into(),number:Some("3".into())}} else {ForgeResourceId::Github {id:"71".into(),node_id:Some("I_71".into()),number:Some("3".into())}},format!("{}/team/repo/{}issues/3",origin.web_base,if provider == ForgeKind::Gitlab {"-/"} else {""})).unwrap();
    let actor=ForgeActingIdentity {account:account.clone(),origin:origin.id.clone(),user_id:"7".into(),login:"actor".into(),authorization_generation:1,binding_generation:Some(1)};
    let payload=ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Comment {body:"Before".into()}};
    let op=ForgeMutationIdentity {operation_id:"019a12a0-0000-7000-8000-000000000002".into(),command_id:"command".into(),context,actor,target,payload_digest:mutations::payload_digest(&payload).unwrap(),payload,precondition:ForgeMutationPrecondition::UpdatedAt {value:"2026-10-17T00:00:00Z".into()},owner:ForgeMutationOwner::Native {binding_id:"binding".into(),native_session_id:"session".into(),process_generation:1,requester:None},subject:ForgeApprovalSubject::Thread {thread_id:"thread".into()}};
    (Fixture {origin,responses:Mutex::new(values.into()),requests:Mutex::new(Vec::new()),account:None},op)
}
fn set(op:&mut ForgeMutationIdentity,mutation:ForgeIssueMutation) {op.payload=ForgeMutationPayload::Issue {mutation};op.payload_digest=mutations::payload_digest(&op.payload).unwrap();}
fn nested(op:&mut ForgeMutationIdentity,mutation:ForgeGitlabIssueMutation) {set(op,ForgeIssueMutation::Gitlab {mutation});}
fn selected()->(ForgeSelectedReleaseAsset,bytes::Bytes) {
    let bytes=bytes::Bytes::from_static(b"private selected bytes");
    (ForgeSelectedReleaseAsset {selection_id:"a".repeat(64),name:"capture.png".into(),size:bytes.len() as u64,sha256:format!("{:x}",Sha256::digest(&bytes)),content_type:"image/png".into()},bytes)
}
#[tokio::test]
async fn incident_create_update_delete_use_native_types_and_exact_fields()->Result<()> {
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab))]);
    op.target.kind=ForgeResourceKind::Repository;op.target.resource=ForgeResourceId::Gitlab {id:"17".into(),number:None};op.target.web_url="https://gitlab.fixture.invalid/team/repo".into();op.precondition=ForgeMutationPrecondition::Create;
    let fields=ForgeGitlabIssueFields {confidential:Some(true),due_date:Some("2028-02-29".into()),weight:Some(5),assignee_ids:Some(vec!["7".into()]),labels:Some(vec!["incident".into()]),milestone_id:Some("4".into()),epic_id:Some("9".into()),merge_request_to_resolve_discussions_of:None};
    let mutation=ForgeGitlabIssueMutation::Create {issue_type:ForgeGitlabIssueType::Incident,title:"Incident".into(),body:"Outage".into(),fields:fields.clone()};nested(&mut op,mutation.clone());
    let request=issue_writes::prepare(&client,&op,match &op.payload {ForgeMutationPayload::Issue {mutation}=>mutation,_=>unreachable!()},&CancellationToken::new()).await?;
    let expected=ApiRequest::mutation(MutationMethod::Post,"projects/17/issues",Some(serde_json::to_vec(&json!({"title":"Incident","description":format!("Outage\n\n{}",mutations::marker(&op)),"issue_type":"incident","confidential":true,"due_date":"2028-02-29","weight":5,"assignee_ids":[7],"labels":"incident","milestone_id":4,"epic_id":9})).unwrap()));
    assert_eq!(request.write_fingerprint()?,expected.write_fingerprint()?);
    let mut landed=issue(true);landed["title"]=json!("Incident");landed["description"]=json!(format!("Outage\n\n{}",mutations::marker(&op)));landed["confidential"]=json!(true);landed["due_date"]=json!("2028-02-29");landed["weight"]=json!(5);landed["assignees"]=json!([{"id":7}]);landed["labels"]=json!(["incident"]);landed["milestone"]=json!({"id":4});landed["epic"]=json!({"id":9});
    client.responses.lock().extend([response(repository(ForgeKind::Gitlab)),response(json!([landed]))]);
    assert!(matches!(gitlab_issues::reconcile(&client,&op,&mutation,&CancellationToken::new()).await?,Reconciliation::Acknowledged(_)));
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(true))]);
    let mutation=ForgeGitlabIssueMutation::Update {issue_type:ForgeGitlabIssueType::Incident,title:Some("Resolved".into()),body:None,fields:ForgeGitlabIssueFields {confidential:Some(false),..Default::default()}};nested(&mut op,mutation.clone());
    let request=gitlab_issues::prepare(&client,&op,&mutation,&CancellationToken::new()).await?;
    let expected=ApiRequest::mutation(MutationMethod::Put,"projects/17/issues/3",Some(serde_json::to_vec(&json!({"title":"Resolved","confidential":false})).unwrap()));assert_eq!(request.write_fingerprint()?,expected.write_fingerprint()?);
    for incident in [false,true] {
        let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(incident))]);let mutation=ForgeGitlabIssueMutation::DeleteIncident {confirmed:true};nested(&mut op,mutation.clone());
        let result=gitlab_issues::prepare(&client,&op,&mutation,&CancellationToken::new()).await;
        if incident {assert_eq!(result?.write_fingerprint()?,ApiRequest::mutation(MutationMethod::Delete,"projects/17/issues/3",None).write_fingerprint()?);} else {assert!(matches!(result,Err(ForgeError::Conflict(_))));}
    }
    Ok(())
}
#[tokio::test]
async fn incidents_filter_assert_types_and_bound_continuations()->Result<()> {
    let mut page=response(json!([issue(true)]))?;page.headers.insert("x-next-page","2".parse().unwrap());
    let (client,op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),Ok(page)]);
    let read=ForgeIssueRead::Incidents {read:ForgeIncidentRead::List {state:"all".into(),search:String::new(),page:1}};
    let data=forge_issues::read(&client,&op.context,&read,&CancellationToken::new()).await?;
    assert!(matches!(&data,ForgeIssueData::Incidents(ForgeIncidentData::List(page)) if page.next_page == Some(2) && page.items.len() == 1));forge_issues::validate_data(&op.context,&read,&data)?;
    assert!(client.requests.lock()[1].query.contains(&("issue_type".into(),"incident".into())));
    for ordinal in [0,21] {let (client,op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab))]);assert!(forge_issues::read(&client,&op.context,&ForgeIssueRead::Incidents {read:ForgeIncidentRead::List {state:"all".into(),search:String::new(),page:ordinal}},&CancellationToken::new()).await.is_err());}
    let (client,op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(json!([issue(false)]))]);assert!(forge_issues::read(&client,&op.context,&read,&CancellationToken::new()).await.is_err());
    let (client,op)=fixture(ForgeKind::Github,vec![response(repository(ForgeKind::Github))]);assert!(matches!(forge_issues::read(&client,&op.context,&read,&CancellationToken::new()).await,Err(ForgeError::Unsupported(_))));
    Ok(())
}
#[tokio::test]
async fn field_conflicts_and_destructive_confirmation_fail_before_send()->Result<()> {
    assert!(!ForgeGitlabIssueMutation::DeleteIncident {confirmed:false}.validate());
    assert!(!ForgeGitlabIssueFields {due_date:Some("2026-02-29".into()),..Default::default()}.validate());
    assert!(!ForgeGitlabIssueFields {due_date:Some("2026-13-01".into()),..Default::default()}.validate());
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(true))]);op.precondition=ForgeMutationPrecondition::UpdatedAt {value:"stale".into()};
    let mutation=ForgeGitlabIssueMutation::Update {issue_type:ForgeGitlabIssueType::Incident,title:Some("Changed".into()),body:None,fields:Default::default()};nested(&mut op,mutation.clone());
    assert!(matches!(gitlab_issues::prepare(&client,&op,&mutation,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));assert!(client.requests.lock().iter().all(|r|!r.is_mutation()));
    Ok(())
}
#[tokio::test]
async fn time_native_endpoints_bind_exact_totals_and_never_replay_spend()->Result<()> {
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(true))]);
    let mutation=ForgeGitlabIssueMutation::TimeTracking {issue_type:ForgeGitlabIssueType::Incident,change:ForgeIssueTimeChange::Spend {seconds:1800,summary:Some("Triage".into())},expected_estimate:0,expected_spent:0};nested(&mut op,mutation.clone());
    let request=gitlab_issues::prepare(&client,&op,&mutation,&CancellationToken::new()).await?;
    let expected=ApiRequest::mutation(MutationMethod::Post,"projects/17/issues/3/add_spent_time",Some(serde_json::to_vec(&json!({"duration":"1800s","summary":format!("Triage\n{}",mutations::marker(&op))})).unwrap()));assert_eq!(request.write_fingerprint()?,expected.write_fingerprint()?);
    let mut receipt=response(json!({"time_estimate":0,"total_time_spent":1800}))?;receipt.status=201;assert!(gitlab_issues::time_receipt(&op,&receipt)?.is_some());
    let mut landed=issue(true);landed["time_stats"]["total_time_spent"]=json!(1800);client.responses.lock().extend([response(repository(ForgeKind::Gitlab)),response(landed)]);
    assert!(matches!(gitlab_issues::reconcile(&client,&op,&mutation,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));assert!(client.requests.lock().iter().all(|r|!r.is_mutation()));
    Ok(())
}
#[tokio::test]
async fn uploads_require_private_bytes_and_capture_native_markdown()->Result<()> {
    let (asset,bytes)=selected();let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(false))]);set(&mut op,ForgeIssueMutation::UploadAttachment {asset:asset.clone()});
    let request=issue_attachments::prepare(&client,&op,Some(bytes.clone()),&CancellationToken::new()).await?;assert!(request.is_mutation());assert_eq!(request.write_fingerprint()?,ApiRequest::gitlab_issue_attachment_upload("17",&asset,bytes)?.write_fingerprint()?);
    let mut receipt=response(json!({"id":8,"url":"/uploads/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/capture.png","markdown":"![capture](/uploads/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/capture.png)"}))?;receipt.status=201;
    let Some(ForgeMutationEvidence::Issue {evidence:ForgeIssueWriteEvidence::AttachmentUploaded {attachment,..}})=issue_attachments::receipt(&client.origin,&op,&receipt)? else {panic!("typed upload receipt")};assert_eq!(attachment.id,"8");assert!(attachment.markdown.contains("/uploads/"));
    assert!(matches!(issue_attachments::reconcile(&client,&op,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(false))]);set(&mut op,ForgeIssueMutation::UploadAttachment {asset});assert!(issue_attachments::prepare(&client,&op,None,&CancellationToken::new()).await.is_err());
    Ok(())
}
#[tokio::test]
async fn github_uploads_require_native_user_permission_and_support_residency()->Result<()> {
    for permission in ["READ","TRIAGE","WRITE","MAINTAIN","ADMIN"] {
        let mut value=issue(false);value["number"]=json!(3);value["node_id"]=json!("I_71");
        let (mut client,mut op)=fixture(ForgeKind::Github,vec![response(repository(ForgeKind::Github)),response(value),response(json!({"data":{"node":{"id":"R_17","databaseId":17,"viewerPermission":permission}}}))]);
        client.account=Some(NativeForgeAccount {id:op.context.account.clone(),origin:op.context.repository.origin.clone(),user_id:"7".into(),login:"actor".into(),method:ForgeAuthMethod::GithubApp,scopes:vec![],installations:vec![],installation_access:vec![],app_install_url:None,verified_ms:1,scope:ForgeCredentialScope::ThisMachine,state:ForgeAccountState::Ready,source_machine:None,authorization_generation:1});
        let (asset,bytes)=selected();set(&mut op,ForgeIssueMutation::UploadAttachment {asset:asset.clone()});let result=issue_attachments::prepare(&client,&op,Some(bytes.clone()),&CancellationToken::new()).await;
        if ["WRITE","MAINTAIN","ADMIN"].contains(&permission) {assert_eq!(result?.write_fingerprint()?,ApiRequest::github_issue_attachment_upload("17",&asset,bytes)?.write_fingerprint()?);} else {assert!(matches!(result,Err(ForgeError::PermissionDenied(_))));}
    }
    for host in ["https://github.com","https://tenant.ghe.com"] {
        let (mut client,mut op)=fixture(ForgeKind::Github,vec![]);client.origin=default_origin(ForgeKind::Github,host)?;op.context.repository.origin=client.origin.id.clone();op.target.origin=client.origin.id.clone();op.actor.origin=client.origin.id.clone();let (asset,_)=selected();set(&mut op,ForgeIssueMutation::UploadAttachment {asset});
        let receipt=response(json!({"url":format!("{host}/user-attachments/assets/abcd-1234")}))?;assert!(issue_attachments::receipt(&client.origin,&op,&receipt)?.is_some());
    }
    Ok(())
}
#[tokio::test]
async fn owned_attachment_deletion_rejects_foreign_uploads_and_missing_confirmation()->Result<()> {
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(false)),response(json!([{"id":8,"filename":"capture.png","size":22,"uploaded_by":{"id":99}}]))]);
    let mutation=ForgeIssueMutation::DeleteOwnAttachment {attachment_id:"8".into(),expected_sha256:"a".repeat(64),confirmed:true};set(&mut op,mutation);assert!(matches!(issue_attachments::prepare(&client,&op,None,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));assert!(client.requests.lock().iter().all(|r|!r.is_mutation()));
    assert!(ForgeIssueMutation::DeleteOwnAttachment {attachment_id:"8".into(),expected_sha256:"a".repeat(64),confirmed:false}.validate().is_err());
    Ok(())
}

#[tokio::test]
async fn linked_merge_request_and_issue_links_match_installed_cli_semantics()->Result<()> {
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(json!({"iid":22,"project_id":17}))]);
    op.target.kind=ForgeResourceKind::Repository;op.target.resource=ForgeResourceId::Gitlab {id:"17".into(),number:None};op.target.web_url="https://gitlab.fixture.invalid/team/repo".into();op.precondition=ForgeMutationPrecondition::Create;
    let mutation=ForgeGitlabIssueMutation::Create {issue_type:ForgeGitlabIssueType::Issue,title:"Discussion follow-up".into(),body:"Details".into(),fields:ForgeGitlabIssueFields {merge_request_to_resolve_discussions_of:Some("22".into()),..Default::default()}};nested(&mut op,mutation.clone());
    let request=gitlab_issues::prepare(&client,&op,&mutation,&CancellationToken::new()).await?;
    let expected=ApiRequest::mutation(MutationMethod::Post,"projects/17/issues",Some(serde_json::to_vec(&json!({"title":"Discussion follow-up","description":format!("Details\n\n{}",mutations::marker(&op)),"issue_type":"issue","merge_request_to_resolve_discussions_of":22})).unwrap()));assert_eq!(request.write_fingerprint()?,expected.write_fingerprint()?);
    for duplicate in [false,true] {
        let mut target_value=issue(false);target_value["id"]=json!(72);target_value["iid"]=json!(4);
        let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(false)),response(target_value),response(if duplicate {json!([{"id":72,"iid":4,"project_id":17,"link_type":"relates_to"}])} else {json!([])})]);
        let mut target=op.target.clone();target.resource=ForgeResourceId::Gitlab {id:"72".into(),number:Some("4".into())};target.web_url="https://gitlab.fixture.invalid/team/repo/-/issues/4".into();
        let mutation=ForgeGitlabIssueMutation::Link {target,link_type:ForgeGitlabIssueLinkType::RelatesTo};nested(&mut op,mutation.clone());let result=gitlab_issues::prepare(&client,&op,&mutation,&CancellationToken::new()).await;
        if duplicate {assert!(matches!(result,Err(ForgeError::Conflict(_))));} else {assert_eq!(result?.write_fingerprint()?,ApiRequest::mutation(MutationMethod::Post,"projects/17/issues/3/links",Some(serde_json::to_vec(&json!({"target_project_id":17,"target_issue_iid":4,"link_type":"relates_to"})).unwrap())).write_fingerprint()?);}
    }
    Ok(())
}
#[tokio::test]
async fn every_time_endpoint_and_destructive_tier_are_typed()->Result<()> {
    for (change,endpoint,body,destructive) in [
        (ForgeIssueTimeChange::Estimate {seconds:3600},"time_estimate",json!({"duration":"3600s"}),false),
        (ForgeIssueTimeChange::ResetEstimate {confirmed:true},"reset_time_estimate",json!({}),true),
        (ForgeIssueTimeChange::ResetSpent {confirmed:true},"reset_spent_time",json!({}),true),
    ] {
        let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(false))]);
        let mutation=ForgeGitlabIssueMutation::TimeTracking {issue_type:ForgeGitlabIssueType::Issue,change,expected_estimate:0,expected_spent:0};nested(&mut op,mutation.clone());
        let request=gitlab_issues::prepare(&client,&op,&mutation,&CancellationToken::new()).await?;let expected=ApiRequest::mutation(MutationMethod::Post,format!("projects/17/issues/3/{endpoint}"),Some(serde_json::to_vec(&body).unwrap()));assert_eq!(request.write_fingerprint()?,expected.write_fingerprint()?);
        assert_eq!(ForgeWriteClass::of(&op.payload).tier() == ForgeApprovalTier::Destructive,destructive);
    }
    assert_eq!(ForgeWriteClass::of(&ForgeMutationPayload::Issue {mutation:ForgeIssueMutation::Gitlab {mutation:ForgeGitlabIssueMutation::DeleteIncident {confirmed:true}}}).tier(),ForgeApprovalTier::Destructive);
    Ok(())
}
#[tokio::test]
async fn owned_upload_deletion_verifies_digest_and_reconciles_absence()->Result<()> {
    let downloaded=ApiResponse {status:200,headers:Default::default(),body:ApiBody::Download(noli_forge::transport::download::DownloadReceipt {status:200,offset:0,bytes:0,total:Some(0),truncated:false,signed:false}),validators:Validators::default(),truncation:None};
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(false)),response(json!([{"id":8,"filename":"empty.txt","size":0,"uploaded_by":{"id":7}}])),Ok(downloaded)]);
    let sha256=format!("{:x}",Sha256::digest(b""));set(&mut op,ForgeIssueMutation::DeleteOwnAttachment {attachment_id:"8".into(),expected_sha256:sha256,confirmed:true});
    assert_eq!(issue_attachments::prepare(&client,&op,None,&CancellationToken::new()).await?.write_fingerprint()?,ApiRequest::mutation(MutationMethod::Delete,"projects/17/uploads/8",None).write_fingerprint()?);
    client.responses.lock().extend([response(repository(ForgeKind::Gitlab)),response(json!([]))]);assert!(matches!(issue_attachments::reconcile(&client,&op,&CancellationToken::new()).await?,Reconciliation::Acknowledged(_)));
    Ok(())
}
#[test]
fn model_upload_arguments_cannot_supply_paths_bytes_or_mutated_metadata() {
    let (asset,bytes)=selected();
    let input=json!({"action":"upload_attachment","asset":asset});
    assert!(serde_json::from_value::<ForgeIssueMutation>(input.clone()).is_ok());
    for key in ["path","bytes","content","file","owner","session_id"] {let mut forged=input.clone();forged[key]=json!("not-user-selection");assert!(serde_json::from_value::<ForgeIssueMutation>(forged).is_err());}
    let (mut asset,_)=selected();asset.sha256="b".repeat(64);assert!(ApiRequest::gitlab_issue_attachment_upload("17",&asset,bytes).is_err());
    let (client,mut op)=fixture(ForgeKind::Github,vec![]);let (asset,_)=selected();set(&mut op,ForgeIssueMutation::UploadAttachment {asset});
    let outside=response(json!({"url":"https://evil.invalid/user-attachments/assets/abcd"})).unwrap();assert!(issue_attachments::receipt(&client.origin,&op,&outside).is_err());
}
#[tokio::test]
async fn provider_permission_denial_commits_no_supported_issue_change()->Result<()> {
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(true)),Err(ForgeError::PermissionDenied("Fixture actor cannot update incidents.".into()))]);
    nested(&mut op,ForgeGitlabIssueMutation::Update {issue_type:ForgeGitlabIssueType::Incident,title:Some("Changed".into()),body:None,fields:Default::default()});
    let cancel=CancellationToken::new();let prepared=mutations::prepare(&client,&op,&cancel).await?;assert!(matches!(mutations::dispatch(&client,prepared,&cancel).await,Err(ForgeError::PermissionDenied(_))));assert_eq!(client.requests.lock().iter().filter(|r|r.is_mutation()).count(),1);
    Ok(())
}

#[tokio::test]
async fn incident_deletion_requires_claimed_success_not_later_absence()->Result<()> {
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab))]);
    let mutation=ForgeGitlabIssueMutation::DeleteIncident {confirmed:true};nested(&mut op,mutation.clone());
    let mut receipt=response(Value::Null)?;receipt.status=204;
    assert!(gitlab_issues::incident_delete_receipt(&op,&receipt)?.is_some());
    receipt.status=404;assert!(gitlab_issues::incident_delete_receipt(&op,&receipt).is_err());
    assert!(matches!(gitlab_issues::reconcile(&client,&op,&mutation,&CancellationToken::new()).await?,Reconciliation::Unknown(_)));
    assert_eq!(client.requests.lock().len(),1);
    Ok(())
}

#[tokio::test(flavor="current_thread")]
async fn selected_attachment_hashing_and_framing_yield_the_async_worker()->Result<()> {
    let (client,mut op)=fixture(ForgeKind::Gitlab,vec![response(repository(ForgeKind::Gitlab)),response(issue(false))]);
    let bytes=bytes::Bytes::from(vec![b'x';8*1024*1024]);
    let asset=ForgeSelectedReleaseAsset {selection_id:"a".repeat(64),name:"capture.png".into(),size:bytes.len() as u64,sha256:format!("{:x}",Sha256::digest(&bytes)),content_type:"image/png".into()};
    set(&mut op,ForgeIssueMutation::UploadAttachment {asset});
    let runnable=tokio::spawn(async {true});
    let request=issue_attachments::prepare(&client,&op,Some(bytes),&CancellationToken::new()).await?;
    assert!(runnable.is_finished(),"Other runnable work must execute while private bytes are hashed and framed.");
    assert!(runnable.await.unwrap());assert!(request.is_mutation());
    Ok(())
}
