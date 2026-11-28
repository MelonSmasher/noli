use std::collections::VecDeque;
use parking_lot::Mutex;
use noli_forge::{repository_admin, mutations, ForgeError, transport::{ApiBody, ApiRequest, ApiResponse, ForgeRequester, MutationMethod, Validators}};
use noli_ui_api::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
const SHA: &str = "1111111111111111111111111111111111111111";
struct Fixture { origin: ForgeOrigin, context: ForgeCacheContext, values: Mutex<VecDeque<Value>>, reads: Mutex<usize>, cancel_on_empty:Mutex<Option<CancellationToken>> }
impl ForgeRequester for Fixture {
    fn origin(&self) -> &ForgeOrigin { &self.origin }
    fn native_account_evidence(&self, context: &ForgeCacheContext) -> Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>, ForgeError> {
        if context != &self.context { return Err(ForgeError::PermissionDenied("Foreign account or stale account generation".into())); } Ok(Some(noli_forge::transport::NativeAccountEvidence::Unknown))
    }
    async fn request(&self, request: ApiRequest, _: &CancellationToken) -> Result<ApiResponse, ForgeError> {
        assert!(!request.is_mutation(), "Preparing or reconciling administration must never send a write");
        *self.reads.lock() += 1;
        let value = self.values.lock().pop_front().expect("Unexpected native read");
        if self.values.lock().is_empty() {if let Some(cancel)=self.cancel_on_empty.lock().take(){cancel.cancel();}}
        if value == json!({"not_found":true}) { return Err(ForgeError::NotFound("fixture absent".into())); }
        if value == json!({"denied":true}) { return Err(ForgeError::PermissionDenied("fixture denied".into())); }
        Ok(response(200, value))
    }
}
fn response(status: u16, value: Value) -> ApiResponse { ApiResponse { status, headers: reqwest::header::HeaderMap::new(), body: ApiBody::Bytes(serde_json::to_vec(&value).unwrap()), validators: Validators::default(), truncation: None } }
fn fixture(gh: bool) -> Fixture {
    let origin=noli_forge::origins::default_origin(if gh {ForgeKind::Github}else{ForgeKind::Gitlab}, "https://forge.fixture.invalid").unwrap();
    let context=ForgeCacheContext { repository:ForgeRepositoryRef {origin:origin.id.clone(),id:if gh {StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}}else{StableRepositoryId::Gitlab {project_id:"17".into()}}},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None };
    Fixture {origin,context,values:Mutex::new(VecDeque::new()),reads:Mutex::new(0),cancel_on_empty:Mutex::new(None)}
}
fn repo(gh: bool) -> Value {
    if gh {json!({"id":17,"node_id":"R_17","full_name":"team/repo","name":"repo","html_url":"https://forge.fixture.invalid/team/repo","description":"old","visibility":"private","private":true,"default_branch":"main","archived":false,"is_template":true,"permissions":{"admin":true,"push":true},"parent":{"id":18,"node_id":"R_18","full_name":"source/repo","html_url":"https://forge.fixture.invalid/source/repo"}})}
    else {json!({"id":17,"path_with_namespace":"team/repo","path":"repo","web_url":"https://forge.fixture.invalid/team/repo","description":"old","visibility":"private","default_branch":"main","archived":false,"permissions":{"project_access":{"access_level":50}}})}
}
fn enqueue(client: &Fixture, operation: &ForgeRepositoryAdminWrite) {
    let gh=client.origin.provider==ForgeKind::Github;
    let mut values=client.values.lock();values.push_back(repo(gh));values.push_back(repo(gh));
    match operation {
        ForgeRepositoryAdminWrite::Create {..}|ForgeRepositoryAdminWrite::Fork {..} => {
            if gh {values.push_back(json!({"id":9,"login":"team"}));}else{values.push_back(json!([{"id":9,"full_path":"team","kind":"group"}]))}
            values.push_back(json!({"not_found":true}));
            if matches!(operation,ForgeRepositoryAdminWrite::Create {from_selected_template:true,..}) {values.push_back(if gh {json!({"name":"main","commit":{"sha":SHA}})}else{json!({"name":"main","commit":{"id":SHA}})});}
        },
        ForgeRepositoryAdminWrite::Transfer {..}=>if gh {values.push_back(json!({"id":9,"login":"team","type":"User"}));}else{values.push_back(json!([{"id":9,"full_path":"team","kind":"group"}]))},
        ForgeRepositoryAdminWrite::Membership {..}=>values.push_back(json!({"not_found":true})),
        ForgeRepositoryAdminWrite::Mirror {direction,..}=>values.push_back(if *direction==ForgeRepositoryMirrorDirection::Push {json!([])}else{json!({"id":4,"url":"https://upstream.invalid/repo.git","enabled":false})}),
        ForgeRepositoryAdminWrite::Sync {..}=>if gh {values.extend([json!({"name":"main","commit":{"sha":SHA}}),json!({"name":"main","commit":{"sha":"2222222222222222222222222222222222222222"}})]);}else{values.push_back(json!({"id":4,"url":"https://upstream.invalid/repo.git","enabled":true,"last_update_at":"old"}));},
        ForgeRepositoryAdminWrite::CatalogPublication {..}=>{values.push_back(if gh {json!({"name":"main","commit":{"sha":SHA}})}else{json!({"name":"main","commit":{"id":SHA}})});values.push_back(json!({"not_found":true}));},
        ForgeRepositoryAdminWrite::Autolink {id:None,..}=>values.push_back(json!([])),
        ForgeRepositoryAdminWrite::IssueTracker {..}=>values.push_back(json!({"not_found":true})),
        _=>{},
    }
}
fn identity(client: &Fixture, operation: ForgeRepositoryAdminWrite, snapshot: ForgeRepositoryAdminSnapshot) -> ForgeMutationIdentity {
    let gh=client.origin.provider==ForgeKind::Github;
    let target=noli_forge::resources::resource_handle(&client.origin,&client.context.account,&client.context.repository.id,ForgeResourceKind::Repository,if gh {ForgeResourceId::Github {id:"17".into(),node_id:Some("R_17".into()),number:None}}else{ForgeResourceId::Gitlab {id:"17".into(),number:None}},"https://forge.fixture.invalid/team/repo".into()).unwrap();
    let payload=ForgeMutationPayload::RepositoryAdmin {operation};
    ForgeMutationIdentity {operation_id:"019a12a0-0000-7000-8000-000000000002".into(),command_id:"admin-fixture".into(),subject:ForgeApprovalSubject::Thread {thread_id:"thread".into()},owner:ForgeMutationOwner::Rpc {session_id:"user".into()},actor:ForgeActingIdentity {origin:client.origin.id.clone(),account:client.context.account.clone(),user_id:"9".into(),login:"actor".into(),authorization_generation:1,binding_generation:Some(1)},context:client.context.clone(),target,payload_digest:mutations::payload_digest(&payload).unwrap(),payload,precondition:ForgeMutationPrecondition::RepositoryAdmin {snapshot}}
}
async fn prepare(client: &Fixture, operation: ForgeRepositoryAdminWrite) -> (ForgeMutationIdentity, ApiRequest) {
    let cancel=CancellationToken::new();enqueue(client,&operation);
    let snapshot=repository_admin::capture(client,&client.context,&operation,&cancel).await.unwrap();
    let identity=identity(client,operation,snapshot);let ForgeMutationPayload::RepositoryAdmin {operation}=&identity.payload else {unreachable!()};enqueue(client,operation);
    let request=repository_admin::prepare(client,&identity,&cancel).await.unwrap();assert!(client.values.lock().is_empty());(identity,request)
}
#[tokio::test]
async fn native_admin_matrix_captures_old_state_without_sending_and_emits_only_typed_routes() {
    for gh in [true,false] {
        let client=fixture(gh);let api=if gh {"repos/team/repo"}else{"projects/17"};
        let operations=vec![
            (ForgeRepositoryAdminWrite::Create {namespace:"team".into(),name:"new".into(),description:"description".into(),visibility:ForgeRepositoryVisibility::Private,from_selected_template:false},MutationMethod::Post,if gh {"user/repos".into()}else{"projects".into()}),
            (ForgeRepositoryAdminWrite::Fork {namespace:"team".into(),name:"new".into()},MutationMethod::Post,format!("{api}/{}",if gh {"forks"}else{"fork"})),
            (ForgeRepositoryAdminWrite::Edit {description:"new".into(),visibility:ForgeRepositoryVisibility::Public,default_branch:"release".into()},if gh {MutationMethod::Patch}else{MutationMethod::Put},api.into()),
            (ForgeRepositoryAdminWrite::Rename {name:"new".into()},if gh {MutationMethod::Patch}else{MutationMethod::Put},api.into()),
            (ForgeRepositoryAdminWrite::Archive,if gh {MutationMethod::Patch}else{MutationMethod::Post},if gh {api.into()}else{format!("{api}/archive")}),
            (ForgeRepositoryAdminWrite::Unarchive,if gh {MutationMethod::Patch}else{MutationMethod::Post},if gh {api.into()}else{format!("{api}/unarchive")}),
            (ForgeRepositoryAdminWrite::Delete,MutationMethod::Delete,api.into()),
            (ForgeRepositoryAdminWrite::Transfer {namespace:"team".into()},if gh {MutationMethod::Post}else{MutationMethod::Put},format!("{api}/transfer")),
            (ForgeRepositoryAdminWrite::Sync {branch:gh.then(||"main".into())},MutationMethod::Post,format!("{api}/{}",if gh {"merge-upstream"}else{"mirror/pull"})),
            (ForgeRepositoryAdminWrite::Membership {user:if gh {"friend".into()}else{"23".into()},role:Some(if gh {ForgeRepositoryRole::Write}else{ForgeRepositoryRole::Developer})},if gh {MutationMethod::Put}else{MutationMethod::Post},if gh {format!("{api}/collaborators/friend")}else{format!("{api}/members")}),
            (ForgeRepositoryAdminWrite::Membership {user:if gh {"friend".into()}else{"23".into()},role:None},MutationMethod::Delete,format!("{api}/{}/{}",if gh {"collaborators"}else{"members"},if gh {"friend"}else{"23"})),
        ];
        for (operation,method,path) in operations {
            let (identity,request)=prepare(&client,operation).await;
            use ForgeRepositoryAdminWrite::*;
            let ForgeMutationPayload::RepositoryAdmin {operation}=&identity.payload else{unreachable!()};
            let body=match operation {
                Create {name,description,..}=>if gh {json!({"name":name,"description":description,"visibility":"private","private":true})}else{json!({"name":name,"path":name,"description":description,"visibility":"private","namespace_id":9})},
                Fork {name,..}=>if gh {json!({"name":name})}else{json!({"name":name,"path":name,"namespace_id":9})},
                Edit {description,default_branch,..}=>json!({"description":description,"default_branch":default_branch,"visibility":"public"}),
                Rename {name}=>if gh {json!({"name":name})}else{json!({"name":name,"path":name})},
                Archive|Unarchive=>if gh {json!({"archived":matches!(operation,Archive)})}else{json!({})},
                Delete|Membership {role:None,..}=>Value::Null,
                Transfer {namespace}=>if gh {json!({"new_owner":namespace})}else{json!({"namespace":9})},
                Sync {branch}=>if gh {json!({"branch":branch})}else{json!({"force":false})},
                Membership {..}=>if gh {json!({"permission":"push"})}else{json!({"user_id":23,"access_level":30})},
                _=>unreachable!(),
            };
            let expected=ApiRequest::mutation(method,path,if body.is_null(){None}else{Some(serde_json::to_vec(&body).unwrap())});
            assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap(),"{operation:?}");
        }
        if gh {let (_,request)=prepare(&client,ForgeRepositoryAdminWrite::Autolink {id:None,key_prefix:"TASK-".into(),url_template:"https://tracker.invalid/tasks/<num>".into(),alphanumeric:false,remove:false}).await;let expected=ApiRequest::mutation(MutationMethod::Post,format!("{api}/autolinks"),Some(serde_json::to_vec(&json!({"key_prefix":"TASK-","url_template":"https://tracker.invalid/tasks/<num>","is_alphanumeric":false})).unwrap()));assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());}
        else {for direction in [ForgeRepositoryMirrorDirection::Pull,ForgeRepositoryMirrorDirection::Push] {
            let push=direction==ForgeRepositoryMirrorDirection::Push;
            let (_,request)=prepare(&client,ForgeRepositoryAdminWrite::Mirror {direction,url:"https://upstream.invalid/repo.git".into(),enabled:true,mirror_id:None}).await;
            let expected=ApiRequest::mutation(if push {MutationMethod::Post}else{MutationMethod::Put},format!("{api}/{}",if push {"remote_mirrors"}else{"mirror/pull"}),Some(serde_json::to_vec(&json!({"url":"https://upstream.invalid/repo.git","enabled":true})).unwrap()));
            assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());
        }}
    }
}
#[tokio::test]
async fn stale_permission_foreign_account_and_modified_payload_send_nothing() {
    let cancel=CancellationToken::new();let client=fixture(true);
    let operation=ForgeRepositoryAdminWrite::Rename {name:"new".into()};enqueue(&client,&operation);
    let snapshot=repository_admin::capture(&client,&client.context,&operation,&cancel).await.unwrap();let mut identity=identity(&client,operation,snapshot);
    identity.actor.account.0.push('x');assert!(matches!(repository_admin::prepare(&client,&identity,&cancel).await,Err(ForgeError::Conflict(_))));identity.actor.account=client.context.account.clone();
    identity.payload_digest="0".repeat(64);assert!(repository_admin::prepare(&client,&identity,&cancel).await.is_err());identity.payload_digest=mutations::payload_digest(&identity.payload).unwrap();
    let mut changed=repo(true);changed["description"]=json!("changed upstream");client.values.lock().extend([repo(true),changed]);
    assert!(matches!(repository_admin::prepare(&client,&identity,&cancel).await,Err(ForgeError::Conflict(_))));
    let mut denied=repo(true);denied["permissions"]["admin"]=json!(false);client.values.lock().extend([repo(true),denied]);assert!(matches!(repository_admin::prepare(&client,&identity,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    let before=*client.reads.lock();let mut foreign=client.context.clone();foreign.account.0.push('x');assert!(repository_admin::capture(&client,&foreign,&ForgeRepositoryAdminWrite::Archive,&cancel).await.is_err());assert_eq!(*client.reads.lock(),before);
    let mut stale=client.context.clone();stale.origin_revision+=1;assert!(repository_admin::capture(&client,&stale,&ForgeRepositoryAdminWrite::Archive,&cancel).await.is_err());assert_eq!(*client.reads.lock(),before);
}
#[tokio::test]
async fn catalog_publication_binds_branch_head_content_and_operation_marker() {
    for gh in [true,false] {
        let client=fixture(gh);let content="---\nname: native-skill\ndescription: Native fixture\n---\nSkill text";
        let operation=ForgeRepositoryAdminWrite::CatalogPublication {git_ref:"main".into(),expected_head:SHA.into(),path:"skills/native/SKILL.md".into(),content:content.into(),message:"Publish native skill".into()};
        let (identity,request)=prepare(&client,operation).await;
        let message=format!("Publish native skill\n\nNoli-Operation: {}\nNoli-Payload: {}",identity.operation_id,identity.payload_digest);
        let expected=ApiRequest::mutation(if gh {MutationMethod::Put}else{MutationMethod::Post},if gh {"repos/team/repo/contents/skills%2Fnative%2FSKILL%2Emd"}else{"projects/17/repository/files/skills%2Fnative%2FSKILL%2Emd"},Some(serde_json::to_vec(&if gh {json!({"branch":"main","content":base64::Engine::encode(&base64::engine::general_purpose::STANDARD,content),"message":message})}else{json!({"branch":"main","content":content,"commit_message":message})}).unwrap()));
        assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());
        let mut stale=identity.clone();if let ForgeMutationPayload::RepositoryAdmin {operation:ForgeRepositoryAdminWrite::CatalogPublication {expected_head,..}}=&mut stale.payload {*expected_head="2".repeat(40);}stale.payload_digest=mutations::payload_digest(&stale.payload).unwrap();if let ForgeMutationPayload::RepositoryAdmin {operation}=&stale.payload{enqueue(&client,operation);}assert!(matches!(repository_admin::prepare(&client,&stale,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    }
}

#[tokio::test]
async fn large_catalog_responses_and_publication_bodies_preserve_state_and_cancellation() {
    for gh in [true,false] {
        let client=fixture(gh);let content="x".repeat(128*1024);
        let operation=ForgeRepositoryAdminWrite::CatalogPublication {git_ref:"main".into(),expected_head:SHA.into(),path:"SKILL.md".into(),content:content.clone(),message:"Publish".into()};
        let enqueue_existing=|| {
            enqueue(&client,&operation);let mut values=client.values.lock();values.pop_back();
            values.push_back(json!({"type":"file","sha":SHA,"blob_id":SHA,"last_commit_id":SHA,"content":"A".repeat(200*1024)}));
        };
        let cancel=CancellationToken::new();enqueue_existing();
        let snapshot=repository_admin::capture(&client,&client.context,&operation,&cancel).await.unwrap();
        let identity=identity(&client,operation.clone(),snapshot);enqueue_existing();
        let request=repository_admin::prepare(&client,&identity,&cancel).await.unwrap();
        let message=format!("Publish\n\nNoli-Operation: {}\nNoli-Payload: {}",identity.operation_id,identity.payload_digest);
        let body=if gh {json!({"branch":"main","content":base64::Engine::encode(&base64::engine::general_purpose::STANDARD,&content),"message":message,"sha":SHA})}else{json!({"branch":"main","content":content,"commit_message":message,"last_commit_id":SHA})};
        let expected=ApiRequest::mutation(MutationMethod::Put,if gh {"repos/team/repo/contents/SKILL%2Emd"}else{"projects/17/repository/files/SKILL%2Emd"},Some(serde_json::to_vec(&body).unwrap()));
        assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());
        enqueue_existing();*client.cancel_on_empty.lock()=Some(cancel.clone());
        assert!(matches!(repository_admin::prepare(&client,&identity,&cancel).await,Err(ForgeError::Cancelled(_))));
    }
}
#[tokio::test]
async fn receipt_is_operation_bound_and_deletion_absence_is_not_success_evidence() {
    let client=fixture(true);let (identity,_)=prepare(&client,ForgeRepositoryAdminWrite::Delete).await;
    let Some(ForgeMutationEvidence::RepositoryAdmin {evidence})=repository_admin::acknowledge(&client,&identity,&response(204,Value::Null)).unwrap()else{panic!("Expected exact native acceptance receipt")};
    let ForgeMutationPayload::RepositoryAdmin {operation}=&identity.payload else{unreachable!()};assert!(operation.matches_evidence(&identity,&evidence));let mut wrong=evidence.clone();wrong.actor_id="another-account-user".into();assert!(!operation.matches_evidence(&identity,&wrong));wrong=evidence.clone();wrong.payload_digest="0".repeat(64);assert!(!operation.matches_evidence(&identity,&wrong));
    client.values.lock().push_back(json!({"not_found":true}));assert!(matches!(repository_admin::reconcile(&client,&identity,&CancellationToken::new()).await.unwrap(),mutations::Reconciliation::Unknown(_)));
}
#[tokio::test]
async fn unsupported_provider_operations_and_credential_urls_fail_before_transport() {
    for gh in [true,false] {let client=fixture(gh);let op=if gh {ForgeRepositoryAdminWrite::Mirror {direction:ForgeRepositoryMirrorDirection::Pull,url:"https://upstream.invalid/repo".into(),enabled:true,mirror_id:None}}else{ForgeRepositoryAdminWrite::Autolink {id:None,key_prefix:"TASK-".into(),url_template:"https://tracker.invalid/<num>".into(),alphanumeric:false,remove:false}};assert!(matches!(repository_admin::capture(&client,&client.context,&op,&CancellationToken::new()).await,Err(ForgeError::Unsupported(_))));assert_eq!(*client.reads.lock(),0);}
    let client=fixture(false);let op=ForgeRepositoryAdminWrite::Mirror {direction:ForgeRepositoryMirrorDirection::Pull,url:"https://user:secret@upstream.invalid/repo".into(),enabled:true,mirror_id:None};assert!(repository_admin::capture(&client,&client.context,&op,&CancellationToken::new()).await.is_err());assert_eq!(*client.reads.lock(),0);
}

#[tokio::test]
async fn synchronization_rejects_upstream_changes_after_human_preview() {
    let client=fixture(true);let operation=ForgeRepositoryAdminWrite::Sync {branch:Some("main".into())};
    enqueue(&client,&operation);let snapshot=repository_admin::capture(&client,&client.context,&operation,&CancellationToken::new()).await.unwrap();
    assert!(snapshot.operation_state.contains("upstream_head"));let identity=identity(&client,operation.clone(),snapshot);
    enqueue(&client,&operation);if let Some(source)=client.values.lock().back_mut(){source["commit"]["sha"]=json!("3333333333333333333333333333333333333333");}
    assert!(matches!(repository_admin::prepare(&client,&identity,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    for gh in [true,false] {
        let client=fixture(gh);client.values.lock().push_back(json!({"denied":true}));
        assert!(matches!(repository_admin::capture(&client,&client.context,&ForgeRepositoryAdminWrite::Archive,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
    }
}

#[tokio::test]
async fn gitlab_external_issue_tracker_is_a_typed_native_autolink_equivalent() {
    let client=fixture(false);
    let operation=ForgeRepositoryAdminWrite::IssueTracker {project_url:"https://tracker.invalid/project".into(),issues_url:"https://tracker.invalid/view?id=:id".into(),new_issue_url:"https://tracker.invalid/new".into(),remove:false};
    let (_,request)=prepare(&client,operation.clone()).await;
    let expected=ApiRequest::mutation(MutationMethod::Put,"projects/17/integrations/custom-issue-tracker",Some(serde_json::to_vec(&json!({"project_url":"https://tracker.invalid/project","issues_url":"https://tracker.invalid/view?id=:id","new_issue_url":"https://tracker.invalid/new","use_inherited_settings":false})).unwrap()));
    assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());
    let (_,request)=prepare(&client,ForgeRepositoryAdminWrite::IssueTracker {project_url:String::new(),issues_url:String::new(),new_issue_url:String::new(),remove:true}).await;
    let expected=ApiRequest::mutation(MutationMethod::Delete,"projects/17/integrations/custom-issue-tracker",None);
    assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());
    let client=fixture(true);assert!(matches!(repository_admin::capture(&client,&client.context,&operation,&CancellationToken::new()).await,Err(ForgeError::Unsupported(_))));assert_eq!(*client.reads.lock(),0);
}

#[tokio::test]
async fn template_creation_captures_source_head_and_native_template_routes() {
    for gh in [true,false] {
        let client=fixture(gh);
        let operation=ForgeRepositoryAdminWrite::Create {namespace:"team".into(),name:"generated".into(),description:"Generated repository".into(),visibility:ForgeRepositoryVisibility::Private,from_selected_template:true};
        let (identity,request)=prepare(&client,operation).await;
        let ForgeMutationPrecondition::RepositoryAdmin {snapshot}=&identity.precondition else {unreachable!()};
        assert!(snapshot.operation_state.contains(SHA));
        let expected=ApiRequest::mutation(MutationMethod::Post,if gh {"repos/team/repo/generate"}else{"projects"},Some(serde_json::to_vec(&if gh {json!({"owner":"team","name":"generated","description":"Generated repository","private":true,"include_all_branches":false})}else{json!({"name":"generated","path":"generated","description":"Generated repository","visibility":"private","namespace_id":9,"use_custom_template":true,"template_project_id":17})}).unwrap()));
        assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());
    }
}
