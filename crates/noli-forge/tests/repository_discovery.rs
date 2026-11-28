use std::collections::VecDeque;
use parking_lot::Mutex;
use noli_forge::{repository_discovery,ForgeError,transport::{ApiBody,ApiRequest,ApiResponse,ForgeRequester,Validators}};
use noli_ui_api::*;
use serde_json::{Value,json};
use tokio_util::sync::CancellationToken;
struct Fixture {origin:ForgeOrigin,context:ForgeCacheContext,values:Mutex<VecDeque<Value>>,requests:Mutex<Vec<ApiRequest>>}
impl ForgeRequester for Fixture {
    fn origin(&self)->&ForgeOrigin {&self.origin}
    fn native_account_evidence(&self,context:&ForgeCacheContext)->Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>,ForgeError> {
        if context!=&self.context {return Err(ForgeError::PermissionDenied("Foreign account or generation".into()));}Ok(Some(noli_forge::transport::NativeAccountEvidence::Unknown))
    }
    async fn request(&self,request:ApiRequest,_:&CancellationToken)->Result<ApiResponse,ForgeError> {
        assert!(!request.is_mutation());self.requests.lock().push(request);
        let value=self.values.lock().pop_front().expect("Unexpected provider request");
        if value==json!({"denied":true}) {return Err(ForgeError::PermissionDenied("Fixture permission denied".into()));}
        let mut headers=reqwest::header::HeaderMap::new();
        let body=if let Some(items)=value.get("page_items") {headers.insert("x-next-page",reqwest::header::HeaderValue::from_static("2"));items}else{&value};
        Ok(ApiResponse {status:200,headers,body:ApiBody::Bytes(serde_json::to_vec(body).unwrap()),validators:Validators::default(),truncation:None})
    }
}
fn fixture(github:bool,values:Vec<Value>)->(Fixture,ForgeCacheContext) {
    let origin=noli_forge::origins::default_origin(if github {ForgeKind::Github}else{ForgeKind::Gitlab},"https://forge.fixture.invalid").unwrap();
    let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:if github {StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}}else{StableRepositoryId::Gitlab {project_id:"17".into()}}},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
    (Fixture {origin,context:context.clone(),values:Mutex::new(values.into()),requests:Mutex::new(vec![])},context)
}
fn repo(github:bool,id:u64)->Value {if github {json!({"id":id,"node_id":format!("R_{id}"),"full_name":"team/repo","html_url":"https://forge.fixture.invalid/team/repo","permissions":{"push":true},"archived":false,"is_template":true})}else{json!({"id":id,"path_with_namespace":"team/repo","web_url":"https://forge.fixture.invalid/team/repo","permissions":{"project_access":{"access_level":40}},"archived":false})}}
#[tokio::test]
async fn repository_discovery_pages_are_bound_to_selected_account_for_both_providers() {
    for github in [true,false] {
        let (client,context)=fixture(github,vec![repo(github,17),json!({"page_items":[repo(github,19)]})]);
        let read=ForgeRepositoryDiscoveryRead::Repositories {scope:ForgeRepositoryDiscoveryScope::ActingAccount,search:None,page:1};
        let data=repository_discovery::read(&client,&context,&read,&CancellationToken::new()).await.unwrap();
        assert_eq!(data.next_page,Some(2));
        let ForgeRepositoryDiscoveryItems::Repositories(values)=&data.items else {panic!("Expected repositories")};
        assert_eq!(values[0].handle.account,context.account);assert_eq!(values[0].handle.repository.provider_id(),"19");
        let mut foreign=context.clone();foreign.account=ForgeAccountId("019a12a0-0000-7000-8000-000000000002".into());
        assert!(repository_discovery::validate_data(&foreign,&read,&data).is_err());
        assert_eq!(client.requests.lock().len(),2);
    }
}
#[tokio::test]
async fn stale_org_and_wrong_account_fail_before_listing() {
    let (client,context)=fixture(true,vec![repo(true,17),json!({"id":99,"login":"team"})]);
    let read=ForgeRepositoryDiscoveryRead::Repositories {scope:ForgeRepositoryDiscoveryScope::Organization {id:"22".into(),path:"team".into()},search:None,page:1};
    assert!(matches!(repository_discovery::read(&client,&context,&read,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));assert_eq!(client.requests.lock().len(),2);
    let (client,mut context)=fixture(false,vec![]);context.authorization_generation+=1;
    assert!(matches!(repository_discovery::read(&client,&context,&read,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));assert!(client.requests.lock().is_empty());
}
#[tokio::test]
async fn search_is_literal_and_rejects_wrong_repository_results() {
    let (client,context)=fixture(true,vec![repo(true,17),json!({"total_count":1,"incomplete_results":false,"items":[{"id":7,"name":"SKILL.md","path":"SKILL.md","repository":{"id":99}}]})]);
    let read=ForgeRepositoryDiscoveryRead::Search {kind:ForgeRepositorySearchKind::Code,phrase:"hello OR repo:other/private".into(),page:1};
    assert!(matches!(repository_discovery::read(&client,&context,&read,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    let requests=client.requests.lock();let q=requests[1].query.iter().find(|(k,_)|k=="q").unwrap();
    assert_eq!(q.1,"\"hello OR repo:other/private\" repo:team/repo");
}
#[tokio::test]
async fn gitlab_search_and_mirrors_remain_project_scoped_and_hide_credentials() {
    let (client,context)=fixture(false,vec![repo(false,17),json!([{"id":1,"project_id":17,"title":"Review","web_url":"https://forge.fixture.invalid/team/repo/-/merge_requests/1"}]),repo(false,17),json!([{"id":2,"url":"https://secret:token@mirror.invalid/team/repo?token=secret","enabled":true,"last_error":"token=secret"}])]);
    let data=repository_discovery::read(&client,&context,&ForgeRepositoryDiscoveryRead::Search {kind:ForgeRepositorySearchKind::Reviews,phrase:"review".into(),page:1},&CancellationToken::new()).await.unwrap();
    assert!(matches!(data.items,ForgeRepositoryDiscoveryItems::Search(_)));
    let data=repository_discovery::read(&client,&context,&ForgeRepositoryDiscoveryRead::Mirrors {page:1},&CancellationToken::new()).await.unwrap();
    let encoded=serde_json::to_string(&data).unwrap();assert!(!encoded.contains("secret"));assert!(!encoded.contains("token"));
}
#[tokio::test]
async fn template_rules_and_permission_observations_are_real_reads() {
    let (client,context)=fixture(true,vec![repo(true,17),json!({"key":"mit","name":"MIT","body":"License body"}),repo(true,17),json!([{"type":"required_status_checks","parameters":{"strict_required_status_checks_policy":true}}]),json!({"denied":true})]);
    let data=repository_discovery::read(&client,&context,&ForgeRepositoryDiscoveryRead::Templates {kind:ForgeRepositoryTemplateKind::License,key:Some("mit".into()),page:1},&CancellationToken::new()).await.unwrap();
    assert!(matches!(data.items,ForgeRepositoryDiscoveryItems::Templates(values) if values[0].body.as_deref()==Some("License body")));
    let data=repository_discovery::read(&client,&context,&ForgeRepositoryDiscoveryRead::RulesetCheck {branch:"main".into()},&CancellationToken::new()).await.unwrap();
    assert!(matches!(data.items,ForgeRepositoryDiscoveryItems::Rules(values) if values[0].definition.contains("strict_required_status_checks_policy")));
    assert!(matches!(repository_discovery::read(&client,&context,&ForgeRepositoryDiscoveryRead::Members {page:1},&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
}
#[test]
fn caller_authority_and_unbounded_pages_never_enter_tool_schema() {
    let request=json!({"action":"read","read":{"resource":"repository_discovery","request":{"read":{"action":"organizations","page":1},"offline":false}},"byte_budget":1024});
    assert!(serde_json::from_value::<ForgeReadToolRequest>(request.clone()).is_ok());
    for field in ["account","origin","repository","owner","url","session_id"] {let mut forged=request.clone();forged["read"]["request"][field]=json!("foreign");assert!(serde_json::from_value::<ForgeReadToolRequest>(forged).is_err());}
    assert!(repository_discovery::validate_read(&ForgeRepositoryDiscoveryRead::Organizations {page:21}).is_err());
}
