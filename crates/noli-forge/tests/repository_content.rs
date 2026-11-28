use std::collections::VecDeque;
use parking_lot::Mutex;
use noli_forge::{repository_content, ForgeError, transport::{ApiBody, ApiRequest, ApiResponse, ForgeRequester, Validators}};
use noli_ui_api::*;
use serde_json::{Value,json};
use tokio_util::sync::CancellationToken;
const SHA:&str="1111111111111111111111111111111111111111";
const TREE:&str="2222222222222222222222222222222222222222";
const BLOB:&str="3333333333333333333333333333333333333333";
struct Fixture { origin: ForgeOrigin, context:ForgeCacheContext, values:Mutex<VecDeque<Value>>, requests:Mutex<Vec<ApiRequest>> }
impl ForgeRequester for Fixture {
    fn origin(&self)->&ForgeOrigin {&self.origin}
    fn native_account_evidence(&self, context:&ForgeCacheContext)->Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>,ForgeError> {
        if context!=&self.context {return Err(ForgeError::PermissionDenied("Wrong account or stale generation".into()));}Ok(Some(noli_forge::transport::NativeAccountEvidence::Unknown))
    }
    async fn request(&self, request:ApiRequest, _: &CancellationToken)->Result<ApiResponse,ForgeError> {
        assert!(!request.is_mutation());self.requests.lock().push(request);
        let value=self.values.lock().pop_front().expect("Unexpected provider request");
        if value==json!({"permission_denied":true}) {return Err(ForgeError::PermissionDenied("fixture denied".into()));}
        let mut headers=reqwest::header::HeaderMap::new();
        let body=if let Some(items)=value.get("page_items") {headers.insert("x-next-page",reqwest::header::HeaderValue::from_static("2"));items}else{&value};
        let bytes=if let Some(raw)=value.get("raw").and_then(Value::as_str) {raw.as_bytes().to_vec()}else{serde_json::to_vec(body).unwrap()};
        Ok(ApiResponse {status:200,headers,body:ApiBody::Bytes(bytes),validators:Validators::default(),truncation:None})
    }
}
fn fixture(github:bool,values:Vec<Value>)->(Fixture,ForgeCacheContext) {
    let provider=if github {ForgeKind::Github}else{ForgeKind::Gitlab};
    let origin=noli_forge::origins::default_origin(provider,"https://forge.fixture.invalid").unwrap();
    let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:if github {StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}}else{StableRepositoryId::Gitlab {project_id:"17".into()}}},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
    (Fixture {origin,context:context.clone(),values:Mutex::new(values.into()),requests:Mutex::new(vec![])},context)
}
fn repo(github:bool)->Value {if github {json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":"https://forge.fixture.invalid/team/repo","permissions":{"push":true}})}else{json!({"id":17,"path_with_namespace":"team/repo","web_url":"https://forge.fixture.invalid/team/repo","permissions":{"project_access":{"access_level":40}}})}}
#[tokio::test]
async fn github_file_is_pinned_to_commit_tree_and_blob_without_symlink_following() {
    let values=vec![repo(true),json!({"sha":SHA,"tree":{"sha":TREE}}),json!({"sha":TREE,"truncated":false,"tree":[{"path":"SKILL.md","sha":BLOB,"mode":"100644","type":"blob"}]}),json!({"sha":BLOB,"size":3,"encoding":"base64","content":"YWJj\n"})];
    let (client,context)=fixture(true,values);let read=ForgeRepositoryContentRead::File {commit_sha:SHA.into(),path:"SKILL.md".into()};
    let data=repository_content::read(&client,&context,&read,&CancellationToken::new()).await.unwrap();
    assert!(matches!(&data.value,ForgeRepositoryContentValue::File {content,sha256,..} if content=="YWJj" && sha256=="ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
    let mut foreign=context.clone();foreign.account=ForgeAccountId("019a12a0-0000-7000-8000-000000000002".into());
    assert!(repository_content::validate_data(&foreign,&read,&data).is_err());
    assert!(client.values.lock().is_empty());
    let (client,context)=fixture(true,vec![repo(true),json!({"sha":SHA,"tree":{"sha":TREE}}),json!({"sha":TREE,"truncated":false,"tree":[{"path":"link","sha":BLOB,"mode":"120000","type":"blob"}]})]);
    assert!(repository_content::read(&client,&context,&ForgeRepositoryContentRead::File {commit_sha:SHA.into(),path:"link".into()},&CancellationToken::new()).await.is_err());
    assert_eq!(client.requests.lock().len(),3);
}
#[tokio::test]
async fn gitlab_tree_pagination_preserves_pinned_ref_and_repository_scope() {
    let (client,context)=fixture(false,vec![repo(false),json!({"page_items":[{"id":BLOB,"path":"src/lib.rs","mode":"100644","type":"blob"}]})]);
    let data=repository_content::read(&client,&context,&ForgeRepositoryContentRead::Directory {commit_sha:SHA.into(),path:"src".into(),page:1},&CancellationToken::new()).await.unwrap();
    assert!(matches!(data.value,ForgeRepositoryContentValue::Directory {next_page:Some(2),truncated:false,..}));
    let requests=client.requests.lock();assert!(requests[1].query.contains(&("ref".into(),SHA.into())));assert!(requests[1].query.contains(&("recursive".into(),"false".into())));
}
#[tokio::test]
async fn wrong_account_stale_context_and_permission_fail_closed() {
    let (client,mut context)=fixture(true,vec![]);context.account=ForgeAccountId("019a12a0-0000-7000-8000-000000000002".into());
    let read=ForgeRepositoryContentRead::History {commit_sha:SHA.into(),path:None,page:1};
    assert!(matches!(repository_content::read(&client,&context,&read,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));assert!(client.requests.lock().is_empty());
    let (client,mut context)=fixture(true,vec![]);context.origin_revision+=1;
    assert!(matches!(repository_content::read(&client,&context,&read,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));assert!(client.requests.lock().is_empty());
    let (client,context)=fixture(false,vec![json!({"permission_denied":true})]);
    assert!(matches!(repository_content::read(&client,&context,&read,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
}
#[tokio::test]
async fn changelog_generation_is_read_only_and_exactly_bounded() {
    let (client,context)=fixture(false,vec![repo(false),json!({"notes":"## 1.0\n- Native changelog"})]);
    let read=ForgeRepositoryContentRead::Changelog {from_sha:SHA.into(),to_sha:TREE.into(),version:"1.0".into()};
    let data=repository_content::read(&client,&context,&read,&CancellationToken::new()).await.unwrap();
    assert!(matches!(data.value,ForgeRepositoryContentValue::Changelog {notes,..} if notes.contains("Native changelog")));
    let requests=client.requests.lock();assert!(requests[1].query.contains(&("from".into(),SHA.into())));assert!(requests[1].query.contains(&("to".into(),TREE.into())));
}
#[test]
fn mutable_refs_traversal_and_unbounded_pages_are_rejected() {
    for p in ["../secret","/etc/passwd","a//b","a\\b"] {assert!(repository_content::validate_read(&ForgeRepositoryContentRead::File {commit_sha:SHA.into(),path:p.into()}).is_err());}
    assert!(repository_content::validate_read(&ForgeRepositoryContentRead::File {commit_sha:"main".into(),path:"a".into()}).is_err());
    assert!(repository_content::validate_read(&ForgeRepositoryContentRead::Directory {commit_sha:SHA.into(),path:"".into(),page:21}).is_err());
}

#[tokio::test]
async fn archives_and_history_carry_exact_bytes_commits_and_continuations() {
    for github in [true,false] {
        let commit=if github {json!({"sha":SHA,"parents":[{"sha":TREE}],"commit":{"message":"Commit message","author":{"name":"Author","date":"2026-10-17T00:00:00Z"}}})}else{json!({"id":SHA,"parent_ids":[TREE],"message":"Commit message","author_name":"Author","authored_date":"2026-10-17T00:00:00Z"})};
        let (client,context)=fixture(github,vec![repo(github),json!({"page_items":[commit]}),repo(github),json!({"raw":"archive bytes"})]);
        let read=ForgeRepositoryContentRead::History {commit_sha:SHA.into(),path:None,page:1};
        let data=repository_content::read(&client,&context,&read,&CancellationToken::new()).await.unwrap();
        assert!(matches!(&data.value,ForgeRepositoryContentValue::History {items,next_page:Some(2),..} if items[0].sha==SHA && items[0].parents==vec![TREE]));
        repository_content::validate_data(&context,&read,&data).unwrap();
        let read=ForgeRepositoryContentRead::Archive {commit_sha:SHA.into(),format:ForgeRepositoryArchiveFormat::Zip};
        let data=repository_content::read(&client,&context,&read,&CancellationToken::new()).await.unwrap();
        assert!(matches!(&data.value,ForgeRepositoryContentValue::Archive {size:13,content,..} if content=="YXJjaGl2ZSBieXRlcw=="));
        repository_content::validate_data(&context,&read,&data).unwrap();
        let mut changed=read.clone();if let ForgeRepositoryContentRead::Archive {commit_sha,..}=&mut changed {*commit_sha=TREE.into();}
        assert!(repository_content::validate_data(&context,&changed,&data).is_err());
        assert!(client.values.lock().is_empty());
    }
}
