//! Actual native downloads against disposable loopback providers, never a user account.
#![allow(clippy::unwrap_used)]
use std::{sync::{Arc,atomic::{AtomicU8,Ordering}},time::Duration};
use noli_forge::{ForgeError,release_storage::ReleaseStorage,releases,transport::{ActorContext,BearerCredential,NativeTransport,TransportConfig}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value,json};
use sha2::{Digest,Sha256};
use tokio::{io::{AsyncReadExt,AsyncWriteExt},net::TcpListener};
use tokio_util::sync::CancellationToken;
const SHA:&str="1111111111111111111111111111111111111111";
const TOKEN:&str="release-download-private-canary";
struct Fixture {base:String,provider:ForgeKind,mode:Arc<AtomicU8>,signed:Arc<Mutex<Vec<bool>>>,stop:CancellationToken}
impl Drop for Fixture {fn drop(&mut self) {self.stop.cancel();}}
impl Fixture {
    async fn start(provider:ForgeKind)->Self {
        let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base=format!("http://{}",listener.local_addr().unwrap());
        let mode=Arc::new(AtomicU8::new(0));let signed=Arc::new(Mutex::new(Vec::new()));let stop=CancellationToken::new();
        let state=(base.clone(),mode.clone(),signed.clone(),stop.clone());
        tokio::spawn(async move {
            loop {
                let connection=tokio::select! {_=state.3.cancelled()=>return,result=listener.accept()=>result};
                let Ok((mut socket,_))=connection else {return;};
                let (base,mode,signed,stop)=state.clone();
                tokio::spawn(async move {
                    let mut bytes=Vec::new();let mut buffer=[0u8;2048];
                    loop {
                        let count=tokio::select! {_=stop.cancelled()=>return,result=socket.read(&mut buffer)=>result.unwrap_or(0)};
                        if count==0 || bytes.len()>16*1024 {return;}
                        bytes.extend_from_slice(&buffer[..count]);
                        if bytes.windows(4).any(|window|window==b"\r\n\r\n") {break;}
                    }
                    let input=String::from_utf8_lossy(&bytes);
                    let target=input.lines().next().and_then(|line|line.split_whitespace().nth(1)).unwrap();
                    let url=url::Url::parse(&format!("http://fixture.invalid{target}")).unwrap();
                    // HTTP routers decode escaped asset path parameters before matching.
                    let decoded=percent_encoding::percent_decode_str(url.path()).decode_utf8().unwrap();
                    let path=decoded.as_ref();
                    let has_auth=input.lines().any(|line|line.to_ascii_lowercase().starts_with("authorization:"));
                    let has_cookie=input.lines().any(|line|line.to_ascii_lowercase().starts_with("cookie:"));
                    let current=mode.load(Ordering::SeqCst);
                    if path=="/signed-release" {
                        signed.lock().push(has_auth || has_cookie);
                        let status=if current==1 {410}else{200};
                        let body=if status==200 {b"abc".as_slice()}else{b"".as_slice()};
                        let response=format!("HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
                        socket.write_all(response.as_bytes()).await.unwrap();socket.write_all(body).await.unwrap();return;
                    }
                    if !input.contains(&format!("Bearer {TOKEN}")) {return;}
                    let github=provider==ForgeKind::Github;
                    let root=if github {"/api/v3/repos/team/repo"}else{"/api/v4/projects/17"};
                    if path==format!("{root}/releases/assets/91") || path==format!("{root}/releases/v1/downloads/app.bin") {
                        let response=format!("HTTP/1.1 302 Found\r\nLocation: {base}/signed-release?private-signed-canary\r\nSet-Cookie: private=must-not-travel\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        socket.write_all(response.as_bytes()).await.unwrap();return;
                    }
                    let digest=if current==2 {"a".repeat(64)}else{format!("{:x}",Sha256::digest(b"abc"))};
                    let asset=if github {json!({"id":91,"name":"app.bin","size":3,"digest":format!("sha256:{digest}"),"browser_download_url":format!("{base}/team/repo/releases/download/v1/app.bin")})}
                        else {json!({"id":91,"name":"app.bin","url":format!("{base}/signed-release"),"direct_asset_url":format!("{base}/team/repo/-/releases/v1/downloads/app.bin"),"link_type":"package"})};
                    let release=if github {json!({"id":7,"tag_name":"v1","name":"Release","body":"Notes","draft":false,"prerelease":false,"html_url":format!("{base}/team/repo/releases/tag/v1"),"author":{"id":19},"created_at":"2026-10-17T00:00:00Z","assets":[asset.clone()]})}
                        else {json!({"tag_name":"v1","name":"Release","description":"Notes","commit":{"id":SHA},"_links":{"self":format!("{base}/team/repo/-/releases/v1")},"created_at":"2026-10-17T00:00:00Z","assets":{"links":[asset.clone()],"sources":[],"count":1}})};
                    let body=if github && path=="/api/v3/repositories/17" {
                        Some(json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":format!("{base}/team/repo")}))
                    } else if !github && path==root {
                        Some(json!({"id":17,"path_with_namespace":"team/repo","web_url":format!("{base}/team/repo")}))
                    } else if github && path==format!("{root}/releases/generate-notes") && input.starts_with("POST ") {
                        Some(json!({"name":"Generated title","body":"Generated notes remain unpublished."}))
                    } else if path==format!("{root}/git/ref/tags/v1") {
                        Some(json!({"ref":"refs/tags/v1","object":{"type":"commit","sha":SHA}}))
                    } else if path==format!("{root}/repository/tags/v1") {
                        Some(json!({"name":"v1","target":SHA,"commit":{"id":SHA}}))
                    } else if path==format!("{root}/releases/tags/v1") || path==format!("{root}/releases/v1") {
                        Some(release)
                    } else if path==format!("{root}/releases/7/assets") || path==format!("{root}/releases/v1/assets/links") {
                        Some(if current==3 {json!([])}else{json!([asset])})
                    } else if path==format!("{root}/releases/v1/assets/links/91") {Some(asset)} else {None};
                    let status=if body.is_some(){200}else{404};
                    let body=serde_json::to_vec(&body.unwrap_or(Value::Null)).unwrap();
                    let response=format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
                    socket.write_all(response.as_bytes()).await.unwrap();socket.write_all(&body).await.unwrap();
                });
            }
        });
        Self {base,provider,mode,signed,stop}
    }
    fn client(&self)->(noli_forge::transport::ForgeClient,ForgeCacheContext) {
        let origin=ForgeOrigin {id:ForgeOriginId(self.base.clone()),provider:self.provider,web_base:self.base.clone(),rest_base:format!("{}/api/{}",self.base,if self.provider==ForgeKind::Github {"v3"}else{"v4"}),graphql_base:None,artifact_registry_base:None,ca_policy:None,revision:1};
        let account=ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into());
        let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:if self.provider==ForgeKind::Github {StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}}else{StableRepositoryId::Gitlab {project_id:"17".into()}}},account:account.clone(),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None};
        let transport=NativeTransport::new(TransportConfig {allow_loopback_http:true,request_timeout:Duration::from_secs(10),requests_per_window:1000,..Default::default()}).unwrap();
        let client=transport.client(origin,None,ActorContext::Account {id:account,credential:BearerCredential::new(TOKEN).unwrap()}).unwrap();
        (client,context)
    }
}

#[tokio::test]
async fn native_release_downloads_strip_redirect_credentials_and_preserve_digest_provenance() {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=Fixture::start(provider).await;let (client,context)=fixture.client();
        let root=tempfile::tempdir().unwrap();let storage=Arc::new(ReleaseStorage::new(root.path()).unwrap());
        let owner=ForgeMutationOwner::Rpc {session_id:"download-session".into()};
        let (file,provenance)=releases::download(&client,&context,"v1","91",storage.stage().await.unwrap(),&CancellationToken::new()).await.unwrap();
        let (ticket,provenance)=storage.install_download(file.file.into_inner(),&context,&owner,provenance).unwrap();
        assert_eq!(provenance.sha256,format!("{:x}",Sha256::digest(b"abc")));
        assert_eq!(provenance.asset_id,"91");assert_eq!(provenance.target_sha,SHA);assert_eq!(provenance.bytes,3);
        assert_eq!(storage.read_download(&ticket,&context,&owner,0,3).unwrap().base64,"YWJj");
        let serialized=serde_json::to_string(&provenance).unwrap();
        assert!(!serialized.contains(TOKEN));assert!(!serialized.contains("signed-canary"));
        assert_eq!(*fixture.signed.lock(),vec![false]);
    }
}

#[tokio::test]
async fn native_release_downloads_distinguish_missing_expired_and_digest_mismatch() {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=Fixture::start(provider).await;let (client,context)=fixture.client();
        let root=tempfile::tempdir().unwrap();let storage=Arc::new(ReleaseStorage::new(root.path()).unwrap());
        for mode in [1,3] {
            fixture.mode.store(mode,Ordering::SeqCst);
            assert!(matches!(releases::download(&client,&context,"v1","91",storage.stage().await.unwrap(),&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
        }
        if provider==ForgeKind::Github {
            fixture.mode.store(2,Ordering::SeqCst);
            let (file,provenance)=releases::download(&client,&context,"v1","91",storage.stage().await.unwrap(),&CancellationToken::new()).await.unwrap();
            assert!(matches!(storage.install_download(file.file.into_inner(),&context,&ForgeMutationOwner::Rpc {session_id:"session".into()},provenance),Err(ForgeError::Conflict(_))));
        }
    }
}

#[tokio::test]
async fn native_github_generated_notes_use_the_typed_read_only_post() {
    let fixture=Fixture::start(ForgeKind::Github).await;let (client,context)=fixture.client();
    let notes=releases::read(&client,&context,&ForgeReleaseRead::GeneratedNotes {tag:"v1".into(),target_sha:SHA.into(),previous_tag:Some("v0".into())},&CancellationToken::new()).await.unwrap();
    let ForgeReleaseData::GeneratedNotes {name,body}=notes else {panic!("generated notes expected");};
    assert_eq!(name,"Generated title");assert_eq!(body,"Generated notes remain unpublished.");
    assert!(fixture.signed.lock().is_empty());
}
