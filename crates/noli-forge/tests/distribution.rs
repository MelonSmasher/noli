//! Bounded metadata, exact deletion preconditions and private secure-file inputs.
use std::collections::VecDeque;
use parking_lot::Mutex;
use noli_forge::{distribution,distribution_download,ForgeError,transport::{ApiBody,ApiRequest,ApiResponse,ForgeRequester,Validators}};
use noli_ui_api::*;
use serde_json::{Value,json};
use sha2::{Digest,Sha256};
use tokio_util::sync::CancellationToken;
struct Reads {origin:ForgeOrigin,responses:Mutex<VecDeque<ApiResponse>>,paths:Mutex<Vec<String>>,download_file:Mutex<Option<std::fs::File>>}
impl ForgeRequester for Reads {
    fn origin(&self)->&ForgeOrigin {&self.origin}
    async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse,ForgeError> {
        assert!(!request.is_mutation(),"preparation must never send a mutation");
        if cancel.is_cancelled(){return Err(ForgeError::Cancelled("cancelled".into()));}
        let key=request.rest_read_cache_key();let download=key.is_none();
        if let Some(path)=key {self.paths.lock().push(path);}
        let mut response=self.responses.lock().pop_front().expect("unexpected provider request");
        if download {
            use std::io::Write;
            let body=response.body.into_bytes()?;
            self.download_file.lock().as_mut().expect("missing staging file").write_all(&body).unwrap();
            response.body=ApiBody::Download(noli_forge::transport::download::DownloadReceipt {status:response.status,offset:0,bytes:body.len() as u64,total:Some(body.len() as u64),truncated:false,signed:false});
        }
        Ok(response)
    }
}
fn response(value:Value)->ApiResponse {raw(serde_json::to_vec(&value).unwrap())}
fn raw(body:Vec<u8>)->ApiResponse {ApiResponse {status:200,headers:Default::default(),body:ApiBody::Bytes(body),validators:Validators::default(),truncation:None}}
fn fixture(github:bool,values:Vec<Value>)->(Reads,ForgeCacheContext) {
    let origin=noli_forge::origins::default_origin(if github{ForgeKind::Github}else{ForgeKind::Gitlab},"https://registry.fixture.invalid").unwrap();
    let repository=if github{StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}}else{StableRepositoryId::Gitlab {project_id:"17".into()}};
    let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:repository},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
    (Reads {origin,responses:Mutex::new(values.into_iter().map(response).collect()),paths:Mutex::new(vec![]),download_file:Mutex::new(None)},context)
}
fn repository(github:bool)->Value {
    if github {json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":"https://registry.fixture.invalid/team/repo","owner":{"type":"Organization"}})}
    else {json!({"id":17,"path_with_namespace":"team/repo","web_url":"https://registry.fixture.invalid/team/repo"})}
}
fn secure()->Value {json!({"id":9,"name":"credentials.bin","checksum_algorithm":"sha256","checksum":format!("{:x}",Sha256::digest(b"private file"))})}
fn package()->Value {json!({"id":7,"name":"app","version":"1.2.3","package_type":"generic"})}
fn staging(client:&Reads)->tempfile::NamedTempFile {
    let file=tempfile::NamedTempFile::new().unwrap();
    *client.download_file.lock()=Some(file.as_file().try_clone().unwrap());file
}
#[tokio::test]
async fn package_lists_are_single_pages_and_do_not_fan_out() {
    let (client,context)=fixture(false,vec![repository(false),json!([package(),{"id":8,"name":"app","version":"1.2.4"}])]);
    let result=distribution::read(&client,&context,&ForgeDistributionRead::Packages {kind:ForgePackageKind::Generic,page:1},&CancellationToken::new()).await.unwrap();
    let ForgeDistributionData::Items {items,next_page,truncated}=result else{panic!("wrong response")};
    assert_eq!(items.len(),2);assert_eq!(items[0].version.as_deref(),Some("1.2.3"));assert_eq!(next_page,None);assert!(!truncated);
    assert_eq!(client.paths.lock().len(),2);assert!(client.responses.lock().is_empty());
}
#[tokio::test]
async fn github_packages_never_disclose_another_repository() {
    let (client,context)=fixture(true,vec![repository(true),repository(true),json!([
        {"id":7,"name":"ours","repository":{"id":17}},
        {"id":8,"name":"foreign-private-canary","repository":{"id":99}},
        {"id":9,"name":"unlinked-private-canary"}
    ])]);
    let data=distribution::read(&client,&context,&ForgeDistributionRead::Packages {kind:ForgePackageKind::Npm,page:1},&CancellationToken::new()).await.unwrap();
    let encoded=serde_json::to_string(&data).unwrap();assert!(!encoded.contains("canary"));
    let ForgeDistributionData::Items {items,..}=data else{panic!("wrong response")};assert_eq!(items.len(),1);assert_eq!(items[0].name,"ours");
    assert!(client.paths.lock().last().unwrap().contains("orgs/team/packages"));
}
#[tokio::test]
async fn github_version_details_check_repository_binding_first() {
    let (client,context)=fixture(true,vec![repository(true),repository(true),json!({"id":7,"name":"app","repository":{"id":99}})]);
    assert!(matches!(distribution::read(&client,&context,&ForgeDistributionRead::Package {kind:ForgePackageKind::Npm,name:"app".into(),version:"91".into()},&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
    assert!(client.responses.lock().is_empty());
}
#[tokio::test]
async fn github_container_version_preserves_tags_and_digest() {
    let digest="a".repeat(64);
    let (client,context)=fixture(true,vec![repository(true),repository(true),json!({"id":7,"name":"image","repository":{"id":17}}),json!({"id":91,"name":format!("sha256:{digest}"),"metadata":{"container":{"tags":["latest","v1"]}}})]);
    let data=distribution::read(&client,&context,&ForgeDistributionRead::ContainerTag {repository_id:"image".into(),tag:"91".into()},&CancellationToken::new()).await.unwrap();
    let ForgeDistributionData::Item {item,..}=data else{panic!("wrong response")};assert_eq!(item.sha256,Some(digest));assert_eq!(item.tags,vec!["latest","v1"]);
}
#[tokio::test]
async fn gitlab_container_tag_lists_and_details_use_project_paths() {
    let (client,context)=fixture(false,vec![repository(false),json!([{"name":"latest","path":"team/repo:latest"}])]);
    let data=distribution::read(&client,&context,&ForgeDistributionRead::ContainerTags {repository_id:"33".into(),page:1},&CancellationToken::new()).await.unwrap();
    let ForgeDistributionData::Items {items,..}=data else{panic!("wrong response")};assert_eq!(items[0].tags,vec!["latest"]);
    assert!(client.paths.lock().last().unwrap().contains("projects/17/registry/repositories/33/tags"));
}
#[tokio::test]
async fn package_delete_rechecks_revision_and_sends_only_exact_version() {
    let (client,context)=fixture(false,vec![repository(false),json!([package()]),package()]);
    let data=distribution::read(&client,&context,&ForgeDistributionRead::Package {kind:ForgePackageKind::Generic,name:"app".into(),version:"1.2.3".into()},&CancellationToken::new()).await.unwrap();
    let ForgeDistributionData::Item {revision,..}=data else{panic!("wrong response")};
    let operation=ForgeDistributionWrite::DeletePackage {kind:ForgePackageKind::Generic,package_id:"7".into(),name:"app".into(),version:"1.2.3".into(),expected_digest:revision,confirmed:true};
    client.responses.lock().extend([response(repository(false)),response(package())]);
    let request=distribution::prepare(&client,&context,&operation,None,&CancellationToken::new()).await.unwrap();assert!(request.is_mutation());assert!(request.write_fingerprint().is_ok());
    let mut changed=package();changed["version"]=json!("1.2.4");client.responses.lock().extend([response(repository(false)),response(changed)]);
    assert!(matches!(distribution::prepare(&client,&context,&operation,None,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
}
#[tokio::test]
async fn secure_file_deletion_requires_human_tier_and_exact_checksum() {
    let operation=ForgeDistributionWrite::DeleteSecureFile {id:"9".into(),name:"credentials.bin".into(),sha256:"a".repeat(64),confirmed:true};
    assert_eq!(ForgeWriteClass::of(&ForgeMutationPayload::Distribution {operation:operation.clone()}).tier(),ForgeApprovalTier::Destructive);
    let (client,context)=fixture(false,vec![repository(false),secure()]);
    assert!(matches!(distribution::prepare(&client,&context,&operation,None,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    let unconfirmed=ForgeDistributionWrite::DeleteSecureFile {id:"9".into(),name:"credentials.bin".into(),sha256:"a".repeat(64),confirmed:false};
    assert!(matches!(distribution::prepare(&client,&context,&unconfirmed,None,&CancellationToken::new()).await,Err(ForgeError::Input(_))));
    assert!(client.responses.lock().is_empty());
}
#[tokio::test]
async fn secure_upload_is_private_digest_bound_multipart() {
    let body=bytes::Bytes::from_static(b"private-secret-canary");
    let file=ForgeSelectedReleaseAsset {selection_id:"a".repeat(64),name:"credentials.bin".into(),size:body.len() as u64,sha256:format!("{:x}",Sha256::digest(&body)),content_type:"application/octet-stream".into()};
    let (client,context)=fixture(false,vec![repository(false)]);
    let operation=ForgeDistributionWrite::CreateSecureFile {file:file.clone()};
    let prepared=distribution::prepare(&client,&context,&operation,Some(body.clone()),&CancellationToken::new()).await.unwrap();
    assert!(!format!("{prepared:?}").contains("private-secret-canary"));assert!(prepared.is_mutation());assert!(prepared.write_fingerprint().is_ok());
    assert!(ApiRequest::gitlab_secure_file_upload("17",&file,bytes::Bytes::from_static(b"changed")).is_err());
    let (client,context)=fixture(false,vec![repository(false)]);
    assert!(distribution::prepare(&client,&context,&operation,None,&CancellationToken::new()).await.is_err());
    assert!(serde_json::from_value::<ForgeDistributionWrite>(json!({"action":"create_secure_file","file":file,"content":"inline-secret-canary"})).is_err());
}
#[tokio::test]
async fn secure_download_checksum_mismatch_never_installs_a_ticket() {
    let file=ForgeDistributionFile::SecureFile {id:"9".into(),name:"credentials.bin".into(),sha256:secure()["checksum"].as_str().unwrap().into()};
    let (client,context)=fixture(false,vec![repository(false),secure()]);client.responses.lock().push_back(raw(b"wrong bytes".to_vec()));
    assert!(matches!(distribution_download::download(&client,&context,&file,staging(&client),&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    let (client,context)=fixture(false,vec![repository(false),secure()]);client.responses.lock().push_back(raw(b"private file".to_vec()));
    let (downloaded,name)=distribution_download::download(&client,&context,&file,staging(&client),&CancellationToken::new()).await.unwrap();
    assert_eq!(std::fs::read(downloaded.path()).unwrap(),b"private file");assert_eq!(name,"credentials.bin");
}
#[tokio::test]
async fn missing_and_expired_downloads_are_not_empty_successes() {
    let file=ForgeDistributionFile::SecureFile {id:"9".into(),name:"credentials.bin".into(),sha256:secure()["checksum"].as_str().unwrap().into()};
    for status in [404,410] {
        let (client,context)=fixture(false,vec![repository(false),secure()]);let mut missing=raw(vec![]);missing.status=status;client.responses.lock().push_back(missing);
        assert!(distribution_download::download(&client,&context,&file,staging(&client),&CancellationToken::new()).await.is_err());
    }
}
#[tokio::test]
async fn context_and_cancellation_fences_precede_metadata() {
    let (client,mut context)=fixture(false,vec![]);context.origin_revision+=1;
    assert!(matches!(distribution::read(&client,&context,&ForgeDistributionRead::SecureFiles {page:1},&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    context.origin_revision-=1;let cancel=CancellationToken::new();cancel.cancel();
    assert!(matches!(distribution::read(&client,&context,&ForgeDistributionRead::SecureFiles {page:1},&cancel).await,Err(ForgeError::Cancelled(_))));
}
#[test]
fn private_manager_requests_reject_scripts_arguments_urls_and_versions_ranges() {
    for (package,version) in [("https://attacker.invalid/pkg","1.0.0"),("@team/app;echo secret","1.0.0"),("@team/app","latest"),("@team/app","^1.0.0"),("@team/app","1"),("@team/app","1.2"),("@team/app","1.2.3.4"),("@team/app","01.2.3"),("@team/app","1.0.0 --script=bad"),("@team/../app","1.0.0")] {
        assert!(distribution::validate_write(&ForgeDistributionWrite::FetchPackage {manager:ForgePackageManager::Npm,package:package.into(),version:version.into()}).is_err());
    }
    assert!(distribution::validate_write(&ForgeDistributionWrite::FetchPackage {manager:ForgePackageManager::Npm,package:"@team/app".into(),version:"1.2.3-beta.1".into()}).is_ok());
}

#[tokio::test]
async fn gitlab_container_metadata_is_global_but_delete_remains_project_scoped() {
    let metadata=json!({"id":33,"project_id":17,"name":"image"});
    let (client,context)=fixture(false,vec![repository(false),metadata.clone()]);
    let data=distribution::read(&client,&context,&ForgeDistributionRead::Container {repository_id:"33".into()},&CancellationToken::new()).await.unwrap();
    let ForgeDistributionData::Item {revision,..}=data else{panic!("wrong response")};
    assert!(client.paths.lock().last().unwrap().starts_with("[\"registry/repositories/33\""));
    let operation=ForgeDistributionWrite::DeleteContainer {repository_id:"33".into(),expected_digest:revision,confirmed:true};
    client.responses.lock().extend([response(repository(false)),response(metadata.clone())]);
    let request=distribution::prepare(&client,&context,&operation,None,&CancellationToken::new()).await.unwrap();
    let expected=ApiRequest::mutation(noli_forge::transport::MutationMethod::Delete,"projects/17/registry/repositories/33",None);
    assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());
    let mut foreign=metadata;foreign["project_id"]=json!(18);
    client.responses.lock().extend([response(repository(false)),response(foreign)]);
    assert!(matches!(distribution::prepare(&client,&context,&operation,None,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
}
