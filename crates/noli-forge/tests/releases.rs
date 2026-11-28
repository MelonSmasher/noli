//! Release intent regressions. Native transport and desktop scenarios remain separate.
use std::{collections::VecDeque, sync::Arc};
use parking_lot::Mutex;
use noli_forge::{releases,release_storage::ReleaseStorage,ForgeError,transport::{ApiBody,ApiRequest,ApiResponse,ForgeRequester,Validators}};
use noli_ui_api::*;
use serde_json::{Value,json};
use tokio_util::sync::CancellationToken;

const SHA:&str="1111111111111111111111111111111111111111";
const OTHER:&str="2222222222222222222222222222222222222222";
const DIGEST:&str="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
struct Reads { origin:ForgeOrigin, values:Mutex<VecDeque<Value>> }
impl ForgeRequester for Reads {
    fn origin(&self)->&ForgeOrigin {&self.origin}
    async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse,ForgeError> {
        assert!(!request.is_mutation(),"preparation and reconciliation must not send writes");
        if cancel.is_cancelled() {return Err(ForgeError::Cancelled("cancelled regression".into()));}
        let value=self.values.lock().pop_front().expect("unexpected provider read");
        if value["_fixture_status"].as_u64()==Some(404) {return Err(ForgeError::NotFound("Absent fixture resource.".into()));}
        Ok(ApiResponse {status:200,headers:Default::default(),body:ApiBody::Bytes(serde_json::to_vec(&value).unwrap()),validators:Validators::default(),truncation:None})
    }
}
fn fixture(values:Vec<Value>)->(Reads,ForgeCacheContext) {
    let origin=noli_forge::origins::default_origin(ForgeKind::Github,"https://forge.fixture.invalid").unwrap();
    let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
    (Reads {origin,values:Mutex::new(values.into())},context)
}
fn repository()->Value {json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":"https://forge.fixture.invalid/team/repo","permissions":{"push":true}})}
fn tag(sha:&str)->Value {json!({"ref":"refs/tags/v1","object":{"type":"commit","sha":sha}})}
fn asset()->Value {json!({"id":91,"name":"app.zip","size":3,"digest":format!("sha256:{DIGEST}"),"browser_download_url":"https://forge.fixture.invalid/team/repo/releases/download/v1/app.zip"})}
fn release(draft:bool)->Value {json!({"id":7,"tag_name":"v1","name":"Release one","body":"<script>untrusted</script>","draft":draft,"prerelease":false,"html_url":"https://forge.fixture.invalid/team/repo/releases/tag/v1","author":{"id":19},"created_at":"2026-10-12T00:00:00Z","assets":[asset()]})}
fn selected()->ForgeSelectedReleaseAsset {ForgeSelectedReleaseAsset {selection_id:DIGEST.into(),name:"app.zip".into(),size:3,sha256:DIGEST.into(),content_type:"application/zip".into()}}
fn publication()->ForgeReleaseWrite {ForgeReleaseWrite::Publish {release_id:"7".into(),tag:"v1".into(),target_sha:SHA.into(),expected_digest:DIGEST.into(),assets:vec![ForgeReleaseAssetDigest {name:"app.zip".into(),size:3,sha256:DIGEST.into()}]}}

#[tokio::test]
async fn interrupted_upload_reconciles_exact_name_and_digest_without_write() {
    let (client,context)=fixture(vec![repository(),release(false),tag(SHA),json!([asset()])]);
    let operation=ForgeReleaseWrite::UploadAsset {release_id:"7".into(),tag:"v1".into(),target_sha:SHA.into(),asset:selected()};
    let evidence=releases::reconcile(&client,&context,&operation,"19",&CancellationToken::new()).await.unwrap().unwrap();
    assert_eq!(evidence.native_id,"91");assert_eq!(evidence.sha256.as_deref(),Some(DIGEST));
    assert!(client.values.lock().is_empty());
}
#[tokio::test]
async fn interrupted_publication_reconciles_without_republishing() {
    let (client,context)=fixture(vec![repository(),release(false),tag(SHA),json!([asset()])]);
    let evidence=releases::reconcile(&client,&context,&publication(),"19",&CancellationToken::new()).await.unwrap().unwrap();
    assert_eq!(evidence.native_id,"7");assert!(client.values.lock().is_empty());
}
#[tokio::test]
async fn interrupted_upload_refuses_duplicate_names_or_wrong_digest() {
    let operation=ForgeReleaseWrite::UploadAsset {release_id:"7".into(),tag:"v1".into(),target_sha:SHA.into(),asset:selected()};
    let mut wrong=asset();wrong["digest"]=json!(format!("sha256:{}","b".repeat(64)));
    for inventory in [json!([asset(),asset()]),json!([wrong])] {
        let (client,context)=fixture(vec![repository(),release(false),tag(SHA),inventory]);
        assert!(matches!(releases::reconcile(&client,&context,&operation,"19",&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    }
}
#[tokio::test]
async fn target_mismatch_blocks_publication_before_any_write() {
    let (client,context)=fixture(vec![repository(),repository(),release(true),tag(OTHER)]);
    assert!(matches!(releases::prepare(&client,&context,&publication(),None,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    assert!(client.values.lock().is_empty());
}
#[tokio::test]
async fn deleted_confirmation_is_required_before_even_a_provider_read() {
    let (client,context)=fixture(vec![]);
    let operation=ForgeReleaseWrite::DeleteAsset {release_id:"7".into(),tag:"v1".into(),target_sha:SHA.into(),asset_id:"91".into(),name:"app.zip".into(),sha256:DIGEST.into(),confirmed:false};
    assert!(matches!(releases::prepare(&client,&context,&operation,None,&CancellationToken::new()).await,Err(ForgeError::Input(_))));
}
#[tokio::test]
async fn server_tag_never_claims_a_signature() {
    let (client,context)=fixture(vec![repository(),tag(SHA)]);
    let operation=ForgeReleaseWrite::ServerUnsignedTag {name:"v1".into(),target_sha:SHA.into()};
    assert!(releases::reconcile(&client,&context,&operation,"19",&CancellationToken::new()).await.unwrap().is_some());
}
#[tokio::test]
async fn foreign_account_context_and_cancelled_reads_fail_closed() {
    let (client,mut context)=fixture(vec![]);context.origin_revision+=1;
    assert!(matches!(releases::read(&client,&context,&ForgeReleaseRead::Tag {name:"v1".into()},&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
    let (client,context)=fixture(vec![]);let cancel=CancellationToken::new();cancel.cancel();
    assert!(matches!(releases::read(&client,&context,&ForgeReleaseRead::Tag {name:"v1".into()},&cancel).await,Err(ForgeError::Cancelled(_))));
}
#[test]
fn paths_and_portable_reserved_filenames_are_not_assets() {
    for name in ["../app.zip","/app.zip","a\\b","CON.zip","LPT1","app.zip.",".hidden","a\0b"] {assert!(releases::validate_filename(name).is_err(),"{name:?}");}
    assert!(releases::validate_filename("app-1.0_arm64.zip").is_ok());
    for tag in ["--force","../v1","v1.lock","refs//v1","v1@{1}","v1\n"] {assert!(releases::validate_tag(tag).is_err(),"{tag:?}");}
}
#[tokio::test]
async fn selected_bytes_are_bound_to_session_context_digest_and_order() {
    let root=tempfile::tempdir().unwrap();let storage=std::sync::Arc::new(ReleaseStorage::new(root.path()).unwrap());let (_,context)=fixture(vec![]);
    let owner=ForgeMutationOwner::Rpc {session_id:"session-a".into()};
    let ticket=storage.begin(&context,&owner,"app.zip".into(),3,"application/zip".into()).await.unwrap();
    assert!(storage.append(&ticket,&context,&owner,1,b"abc".to_vec()).await.is_err());
    assert!(storage.append(&ticket,&context,&ForgeMutationOwner::Rpc {session_id:"session-b".into()},0,b"abc".to_vec()).await.is_err());
    storage.append(&ticket,&context,&owner,0,b"abc".to_vec()).await.unwrap();
    let selected=storage.seal(&ticket,&context,&owner).await.unwrap();
    assert_eq!(selected.sha256,"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(storage.bytes(&selected,&context,&owner).unwrap().as_ref(),b"abc");
    let mut changed=selected.clone();changed.name="other.zip".into();assert!(storage.bytes(&changed,&context,&owner).is_err());
    let mut revoked=context.clone();revoked.authorization_generation+=1;assert!(storage.bytes(&selected,&revoked,&owner).is_err());
    assert!(storage.discard(&ticket,&context,&owner,false).is_err());
    storage.discard(&ticket,&context,&owner,true).unwrap();assert!(storage.bytes(&selected,&context,&owner).is_err());
}
#[tokio::test]
async fn concurrent_storage_instances_do_not_reclaim_live_selections() {
    let root=tempfile::tempdir().unwrap();let first=std::sync::Arc::new(ReleaseStorage::new(root.path()).unwrap());let (_,context)=fixture(vec![]);
    let owner=ForgeMutationOwner::Rpc {session_id:"session".into()};
    let ticket=first.begin(&context,&owner,"empty.zip".into(),0,"application/zip".into()).await.unwrap();
    let _second=ReleaseStorage::new(root.path()).unwrap();assert!(first.seal(&ticket,&context,&owner).await.is_ok());
}

#[tokio::test]
async fn native_selected_files_cannot_borrow_rpc_or_another_attachment_identity() {
    let root=tempfile::tempdir().unwrap();let storage=std::sync::Arc::new(ReleaseStorage::new(root.path()).unwrap());let (_,context)=fixture(vec![]);
    let owner=ForgeMutationOwner::Native {binding_id:"binding".into(),native_session_id:"native-session".into(),process_generation:7,requester:None};
    let ticket=storage.begin(&context,&owner,"empty.zip".into(),0,"application/zip".into()).await.unwrap();
    let selected=storage.seal(&ticket,&context,&owner).await.unwrap();
    assert!(storage.bytes(&selected,&context,&owner).is_ok());
    for foreign in [ForgeMutationOwner::Rpc {session_id:"native-session".into()},ForgeMutationOwner::Native {binding_id:"binding".into(),native_session_id:"native-session".into(),process_generation:8,requester:None},ForgeMutationOwner::Native {binding_id:"other-binding".into(),native_session_id:"native-session".into(),process_generation:7,requester:None},ForgeMutationOwner::Native {binding_id:"binding".into(),native_session_id:"native-session".into(),process_generation:7,requester:Some("0-Explore".into())}] {
        assert!(storage.bytes(&selected,&context,&foreign).is_err());
    }
}

#[tokio::test]
async fn release_and_tag_handles_carry_native_identity_and_reject_foreign_cache_context() {
    let cancel=CancellationToken::new();
    let (client,context)=fixture(vec![repository(),release(false),tag(SHA)]);
    let read=ForgeReleaseRead::Detail {tag:"v1".into()};
    let mut data=releases::read(&client,&context,&read,&cancel).await.unwrap();
    releases::validate_data(&context,&read,&data).unwrap();
    let ForgeReleaseData::Detail(value)=&mut data else {panic!("expected release");};
    assert_eq!(value.handle.kind,ForgeResourceKind::Release);
    assert!(matches!(&value.handle.resource,ForgeResourceId::Github {id,..} if id=="7"));
    value.handle.account=ForgeAccountId("019a12a0-0000-7000-8000-000000000002".into());
    assert!(releases::validate_data(&context,&read,&data).is_err());
    let (client,context)=fixture(vec![repository(),tag(SHA)]);
    let read=ForgeReleaseRead::Tag {name:"v1".into()};
    let data=releases::read(&client,&context,&read,&cancel).await.unwrap();
    releases::validate_data(&context,&read,&data).unwrap();
    let ForgeReleaseData::Tag(value)=data else {panic!("expected tag");};
    assert!(matches!(&value.handle.resource,ForgeResourceId::GithubTag {name} if name=="v1"));
    assert_eq!(value.handle.web_url,"https://forge.fixture.invalid/team/repo/releases/tag/v1");
}

#[test]
fn readonly_tickets_are_bounded_owner_bound_and_never_upload_selections() {
    let root=tempfile::tempdir().unwrap();let storage=ReleaseStorage::new(root.path()).unwrap();let (_,context)=fixture(vec![]);
    let owner=ForgeMutationOwner::Native {binding_id:"binding".into(),native_session_id:"native".into(),process_generation:7,requester:Some("0-Download".into())};
    let file=storage.install_readonly(bytes::Bytes::from_static(b"abcdef"),&context,&owner,"attestation.json".into()).unwrap();
    let first=storage.read_download(&file.selection_id,&context,&owner,0,3).unwrap();
    assert_eq!(first.base64,"YWJj");assert!(!first.eof);assert_eq!(first.total_bytes,6);assert!(first.provenance.is_none());
    let second=storage.read_download(&file.selection_id,&context,&owner,3,32*1024).unwrap();
    assert_eq!(second.base64,"ZGVm");assert!(second.eof);assert_eq!(second.sha256,file.sha256);
    assert!(storage.read_download(&file.selection_id,&context,&owner,6,1).unwrap().eof);
    for (offset,length) in [(7,1),(0,0),(0,32769)] {assert!(storage.read_download(&file.selection_id,&context,&owner,offset,length).is_err());}
    assert!(storage.bytes(&file,&context,&owner).is_err());
    assert!(storage.ensure_selection(&file,&context,&owner).is_err());
    for field in ["binding","session","generation","main","sibling"] {
        let mut other=owner.clone();
        if let ForgeMutationOwner::Native {binding_id,native_session_id,process_generation,requester}=&mut other {
            match field {"binding"=>*binding_id="other-binding".into(),"session"=>*native_session_id="other-session".into(),"generation"=>*process_generation+=1,
                "main"=>*requester=None,"sibling"=>*requester=Some("0-OtherChild".into()),_=>unreachable!()}
        }
        assert!(storage.read_download(&file.selection_id,&context,&other,0,1).is_err(),"{field}");
    }
    let mut changed=context.clone();changed.authorization_generation+=1;
    assert!(storage.read_download(&file.selection_id,&changed,&owner,0,1).is_err());
    storage.discard(&file.selection_id,&context,&owner,true).unwrap();
    assert!(storage.ensure_download(&file.selection_id,&context,&owner).is_err());
}

#[tokio::test]
async fn downloaded_release_digest_mismatch_never_installs_a_ticket() {
    use std::io::Write;
    let root=tempfile::tempdir().unwrap();let storage=Arc::new(ReleaseStorage::new(root.path()).unwrap());let (_,context)=fixture(vec![]);
    let owner=ForgeMutationOwner::Rpc {session_id:"session".into()};
    let mut file=storage.stage().await.unwrap();file.write_all(b"abc").unwrap();
    let provenance=ForgeReleaseAssetProvenance {context:context.clone(),tag:"v1".into(),target_sha:SHA.into(),asset_id:"91".into(),asset_name:"app.zip".into(),sha256:DIGEST.into(),bytes:3,fetched_ms:1};
    assert!(matches!(storage.install_download(file,&context,&owner,provenance),Err(ForgeError::Conflict(_))));
}

#[test]
fn generic_files_cannot_acquire_release_provenance_or_exceed_storage_bounds() {
    let root=tempfile::tempdir().unwrap();let storage=ReleaseStorage::new(root.path()).unwrap();let (_,context)=fixture(vec![]);
    let owner=ForgeMutationOwner::Rpc {session_id:"session".into()};
    assert!(storage.install_readonly(bytes::Bytes::from_static(b"abc"),&context,&owner,"../escape".into()).is_err());
    for index in 0..16 {
        storage.install_readonly(bytes::Bytes::new(),&context,&owner,format!("bundle-{index}.json")).unwrap();
    }
    assert!(storage.install_readonly(bytes::Bytes::new(),&context,&owner,"overflow.json".into()).is_err());
}

fn content(options:ForgeReleaseOptions)->ForgeReleaseContent {
    ForgeReleaseContent {name:"Release one".into(),body:"<script>untrusted</script>".into(),draft:false,prerelease:false,options:Some(options)}
}
fn options()->ForgeReleaseOptions {ForgeReleaseOptions {make_latest:None,discussion_category:None,milestones:None,released_at:None}}
fn gitlab_fixture(values:Vec<Value>)->(Reads,ForgeCacheContext) {
    let (mut client,mut context)=fixture(values);
    client.origin=noli_forge::origins::default_origin(ForgeKind::Gitlab,"https://forge.fixture.invalid").unwrap();
    context.repository.id=StableRepositoryId::Gitlab {project_id:"17".into()};
    (client,context)
}
fn gitlab_repository()->Value {json!({"id":17,"path_with_namespace":"team/repo","web_url":"https://forge.fixture.invalid/team/repo","permissions":{"project_access":{"access_level":40}}})}
fn gitlab_tag()->Value {json!({"name":"v1","target":SHA,"commit":{"id":SHA}})}
fn absent()->Value {json!({"_fixture_status":404})}

#[tokio::test]
async fn native_generated_notes_are_bounded_reads_and_latest_is_provider_selected() {
    let (client,context)=fixture(vec![repository(),json!({"name":"Generated title","body":"Generated body"})]);
    let read=ForgeReleaseRead::GeneratedNotes {tag:"v1".into(),target_sha:SHA.into(),previous_tag:Some("v0".into())};
    let notes=releases::read(&client,&context,&read,&CancellationToken::new()).await.unwrap();
    releases::validate_data(&context,&read,&notes).unwrap();
    assert!(matches!(notes,ForgeReleaseData::GeneratedNotes {name,body} if name=="Generated title" && body=="Generated body"));
    let request=ApiRequest::github_release_notes("team","repo","v1",SHA,Some("v0")).unwrap();
    assert!(!request.is_mutation());assert!(request.rest_read_cache_key().is_none());assert!(request.write_fingerprint().is_err());
    assert!(ApiRequest::github_release_notes("team/foreign","repo","v1",SHA,None).is_err());
    let (client,context)=fixture(vec![repository(),release(false),tag(SHA)]);
    let latest=releases::read(&client,&context,&ForgeReleaseRead::Latest,&CancellationToken::new()).await.unwrap();
    releases::validate_data(&context,&ForgeReleaseRead::Latest,&latest).unwrap();
    assert!(matches!(latest,ForgeReleaseData::Detail(value) if value.id=="7"));
    let (client,context)=gitlab_fixture(vec![gitlab_repository()]);
    assert!(matches!(releases::read(&client,&context,&read,&CancellationToken::new()).await,Err(ForgeError::Unsupported(_))));
}

#[tokio::test]
async fn creation_transmits_provider_specific_metadata_and_rejects_cross_provider_options() {
    use noli_forge::transport::MutationMethod;
    let mut selected=options();selected.make_latest=Some(ForgeReleaseLatest::True);selected.discussion_category=Some("Announcements".into());
    let operation=ForgeReleaseWrite::Create {tag:"v1".into(),target_sha:SHA.into(),content:content(selected)};
    let (client,context)=fixture(vec![repository(),repository(),tag(SHA),absent()]);
    let request=releases::prepare(&client,&context,&operation,None,&CancellationToken::new()).await.unwrap().into_request();
    let expected=ApiRequest::mutation(MutationMethod::Post,"repos/team/repo/releases",Some(serde_json::to_vec(&json!({
        "tag_name":"v1","target_commitish":SHA,"name":"Release one","body":"<script>untrusted</script>","draft":false,"prerelease":false,
        "make_latest":"true","discussion_category_name":"Announcements"
    })).unwrap()));
    assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());
    let mut selected=options();selected.milestones=Some(vec!["Stable".into()]);selected.released_at=Some("2026-10-17T12:00:00Z".into());
    let operation=ForgeReleaseWrite::Create {tag:"v1".into(),target_sha:SHA.into(),content:content(selected)};
    let (client,context)=gitlab_fixture(vec![gitlab_repository(),gitlab_repository(),gitlab_tag(),absent(),absent()]);
    let request=releases::prepare(&client,&context,&operation,None,&CancellationToken::new()).await.unwrap().into_request();
    let expected=ApiRequest::mutation(MutationMethod::Post,"projects/17/releases",Some(serde_json::to_vec(&json!({
        "tag_name":"v1","name":"Release one","description":"<script>untrusted</script>","milestones":["Stable"],"released_at":"2026-10-17T12:00:00Z"
    })).unwrap()));
    assert_eq!(request.write_fingerprint().unwrap(),expected.write_fingerprint().unwrap());
    let (client,context)=fixture(vec![repository(),repository(),tag(SHA),absent()]);
    assert!(matches!(releases::prepare(&client,&context,&operation,None,&CancellationToken::new()).await,Err(ForgeError::Unsupported(_))));
}

#[tokio::test]
async fn reconciliation_requires_latest_and_exact_discussion_category_observations() {
    let mut selected=options();selected.make_latest=Some(ForgeReleaseLatest::True);selected.discussion_category=Some("Announcements".into());
    let operation=ForgeReleaseWrite::Create {tag:"v1".into(),target_sha:SHA.into(),content:content(selected)};
    let mut observed=release(false);observed["discussion_url"]=json!("https://forge.fixture.invalid/team/repo/discussions/12");
    for category in ["Announcements","Different"] {
        let discussion=json!({"data":{"repository":{"id":"R_17","discussion":{"url":"https://forge.fixture.invalid/team/repo/discussions/12","category":{"name":category}}}}});
        let (client,context)=fixture(vec![repository(),observed.clone(),tag(SHA),json!({"id":7}),discussion]);
        let evidence=releases::reconcile(&client,&context,&operation,"19",&CancellationToken::new()).await.unwrap();
        assert_eq!(evidence.is_some(),category=="Announcements");
    }
    let (client,context)=fixture(vec![repository(),observed,tag(SHA),json!({"id":8})]);
    assert!(releases::reconcile(&client,&context,&operation,"19",&CancellationToken::new()).await.unwrap().is_none());
}

#[tokio::test]
async fn gitlab_arbitrary_asset_links_are_exact_and_do_not_claim_checksums() {
    let operation=ForgeReleaseWrite::GitlabAssetLink {tag:"v1".into(),target_sha:SHA.into(),name:"manual.pdf".into(),url:"https://downloads.example.org/manual.pdf".into(),link_type:ForgeReleaseLinkType::Other,direct_asset_path:None};
    let asset=json!({"id":91,"name":"manual.pdf","url":"https://downloads.example.org/manual.pdf","direct_asset_url":"https://downloads.example.org/manual.pdf","link_type":"other"});
    let release=json!({"tag_name":"v1","name":"Release one","description":"Notes","commit":{"id":SHA},"created_at":"2026-10-17T00:00:00Z","_links":{"self":"https://forge.fixture.invalid/team/repo/-/releases/v1"},"assets":{"links":[asset.clone()],"sources":[],"count":1}});
    let (client,context)=gitlab_fixture(vec![gitlab_repository(),release,gitlab_tag(),absent(),json!([asset.clone()]),asset]);
    let evidence=releases::reconcile(&client,&context,&operation,"19",&CancellationToken::new()).await.unwrap().unwrap();
    assert!(operation.matches_evidence(&evidence));assert!(evidence.sha256.is_none());
    for url in ["file:///etc/passwd","https://user:password@example.org/file","http://example.org/file"] {
        let mut invalid=operation.clone();if let ForgeReleaseWrite::GitlabAssetLink {url:destination,..}=&mut invalid {*destination=url.into();}
        assert!(releases::validate_write(&invalid).is_err());
    }
}

#[tokio::test]
async fn attestation_inventory_never_downloads_bytes_to_fill_missing_provider_digests() {
    let mut raw=asset();raw.as_object_mut().unwrap().remove("digest");raw.as_object_mut().unwrap().remove("size");
    let mut observed=release(false);observed["assets"]=json!([raw.clone()]);
    let (client,context)=fixture(vec![repository(),observed,tag(SHA),json!([raw])]);
    let inventory=releases::attestation_assets(&client,&context,"v1",1,&CancellationToken::new()).await.unwrap();
    assert_eq!(inventory.items.len(),1);assert!(inventory.items[0].sha256.is_none());assert!(inventory.items[0].size.is_none());
    assert!(client.values.lock().is_empty());
}

#[tokio::test]
async fn gitlab_recovery_checks_milestone_titles_and_release_time_not_only_notes() {
    let mut selected=options();selected.milestones=Some(vec!["Beta".into(),"Stable".into()]);selected.released_at=Some("2026-10-17T12:00:00Z".into());
    let operation=ForgeReleaseWrite::Create {tag:"v1".into(),target_sha:SHA.into(),content:content(selected)};
    for released_at in ["2026-10-17T14:00:00+02:00","2026-10-17T13:00:00Z"] {
        let observed=json!({"tag_name":"v1","name":"Release one","description":"<script>untrusted</script>","author":{"id":19},"commit":{"id":SHA},
            "created_at":"2026-10-17T00:00:00Z","released_at":released_at,"milestones":[{"title":"Stable"},{"title":"Beta"}],
            "_links":{"self":"https://forge.fixture.invalid/team/repo/-/releases/v1"},"assets":{"links":[],"sources":[],"count":0}});
        let (client,context)=gitlab_fixture(vec![gitlab_repository(),observed,gitlab_tag(),absent()]);
        assert_eq!(releases::reconcile(&client,&context,&operation,"19",&CancellationToken::new()).await.unwrap().is_some(),released_at.ends_with("+02:00"));
    }
    let mut invalid=operation;
    if let ForgeReleaseWrite::Create {content,..}=&mut invalid {content.options.as_mut().unwrap().released_at=Some("yesterday".into());}
    assert!(releases::validate_write(&invalid).is_err());
}
