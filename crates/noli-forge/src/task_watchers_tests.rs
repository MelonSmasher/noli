//! Consumer facts from the real paginated issue reader. No cross-poll role fixture cache.
#![allow(clippy::unwrap_used,clippy::expect_used,clippy::panic)]
use super::*;
use crate::transport::{ApiBody,ApiResponse,Validators};
use parking_lot::Mutex;
use serde_json::{Value,json};

struct History {
    origin:ForgeOrigin,
    permissions:Mutex<Vec<String>>,
    revoked:std::sync::atomic::AtomicBool,
    changed_login:std::sync::atomic::AtomicBool,
    edited:std::sync::atomic::AtomicBool,
}
impl ForgeRequester for History {
    fn origin(&self)->&ForgeOrigin {&self.origin}
    async fn request(&self,request:ApiRequest,cancel:&CancellationToken)->Result<ApiResponse,ForgeError> {
        if cancel.is_cancelled() {return Err(ForgeError::Cancelled("History fixture cancelled.".into()));}
        let (path,query,_):(String,Vec<(String,String)>,usize)=serde_json::from_str(&request.rest_read_cache_key().unwrap()).unwrap();
        let github=self.origin.provider==ForgeKind::Github;
        let mut headers=reqwest::header::HeaderMap::new();
        let body=if path=="repositories/17" || path=="projects/17" {
            if github {json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":"https://forge.fixture.invalid/team/repo"})}
            else {json!({"id":17,"path_with_namespace":"team/repo","web_url":"https://forge.fixture.invalid/team/repo"})}
        } else if path.ends_with("/timeline") || path.ends_with("/notes") {
            let page=query.iter().find(|(name,_)|name=="page").unwrap().1.parse::<u32>().unwrap();
            assert!(page<=2);
            if page==1 {
                let endpoint=if github {"repos/team/repo/issues/7/timeline"} else {"projects/17/issues/7/notes"};
                let extra=if github {""}else{"&sort=asc&order_by=created_at"};
                headers.insert("link",format!("<{}/{endpoint}?page=2&per_page=50{extra}>; rel=\"next\"",self.origin.rest_base).parse().unwrap());
            }
            let comment=|id:u64,author:Option<u64>| {
                let mut value=json!({"id":id,"event":"commented","system":false,"created_at":"2026-01-01T00:00:00Z","body":if id==1 && self.edited.load(std::sync::atomic::Ordering::SeqCst) {"old comment edited"}else{"unchanged"}});
                let user=author.map(|id|json!({"id":id,"login":if page==2 && id==4 && self.changed_login.load(std::sync::atomic::Ordering::SeqCst) {"different-login"}else if id==4 {"writer"}else {"other"},"username":format!("writer-{id}")})).unwrap_or(Value::Null);
                value[if github {"user"}else{"author"}]=user;value
            };
            if page==1 {json!((1..=30).map(|id|comment(id,Some(4))).collect::<Vec<_>>())}
            else {json!([comment(31,Some(4)),comment(32,Some(5)),comment(33,Some(6)),comment(34,None)])}
        } else if path.contains("/collaborators/") || path.contains("/members/all/") {
            let id=if path.contains("/writer/") || path.ends_with("/4") {4}else{5};
            self.permissions.lock().push(path);
            let revoked=self.revoked.load(std::sync::atomic::Ordering::SeqCst);
            if github {json!({"user":{"id":id},"permission":if revoked {"read"}else{"write"}})}
            else {json!({"id":id,"access_level":if revoked {10}else{30}})}
        } else {panic!("Unexpected history endpoint: {path}")};
        Ok(ApiResponse {status:200,headers,body:ApiBody::Bytes(serde_json::to_vec(&body).unwrap()),validators:Validators::default(),truncation:None})
    }
}
fn history(provider:ForgeKind)->(History,ForgeCacheContext,ForgeResourceHandle) {
    let origin=crate::origins::default_origin(provider,"https://forge.fixture.invalid").unwrap();
    let repository=if provider==ForgeKind::Github {StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}}else{StableRepositoryId::Gitlab {project_id:"17".into()}};
    let context=ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(),id:repository.clone()},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:origin.revision,ca_policy:None};
    let handle=ForgeResourceHandle {origin:origin.id.clone(),account:context.account.clone(),repository,kind:ForgeResourceKind::Issue,resource:if provider==ForgeKind::Github {ForgeResourceId::Github {id:"91".into(),node_id:Some("I_91".into()),number:Some("7".into())}}else{ForgeResourceId::Gitlab {id:"91".into(),number:Some("7".into())}},web_url:format!("https://forge.fixture.invalid/team/repo/{}7",if provider==ForgeKind::Github {"issues/"}else{"-/issues/"})};
    (History {origin,permissions:Default::default(),revoked:false.into(),changed_login:false.into(),edited:false.into()},context,handle)
}
#[tokio::test]
async fn author_permissions_span_pages_but_revalidate_next_observation() {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let (client,context,handle)=history(provider);
        let cancel=CancellationToken::new();
        let observed=issue_events(&client,&context,&handle,&["6".into()],&cancel).await.unwrap();
        assert_eq!(observed.facts.len(),34);
        assert_eq!(client.permissions.lock().len(),2,"permission cost follows distinct non-allowlisted authors, not comments or pages");
        assert_eq!(observed.facts.iter().filter(|fact|fact.role==AuthorRole::VerifiedWriter).count(),32);
        assert_eq!(observed.facts.iter().filter(|fact|fact.role==AuthorRole::Allowlisted).count(),1);
        assert_eq!(observed.facts.iter().filter(|fact|fact.role==AuthorRole::Unknown).count(),1);
        client.revoked.store(true,std::sync::atomic::Ordering::SeqCst);
        client.edited.store(true,std::sync::atomic::Ordering::SeqCst);
        let next=issue_events(&client,&context,&handle,&["6".into()],&cancel).await.unwrap();
        assert_eq!(client.permissions.lock().len(),4,"the next poll must not inherit a previously verified role");
        assert_eq!(next.facts.iter().filter(|fact|fact.role==AuthorRole::VerifiedWriter).count(),0);
        assert_ne!(observed.facts[0].digest,next.facts[0].digest,"old-page edits remain inside the frontier");
        let mut changed=context.clone();changed.authorization_generation+=1;
        issue_events(&client,&changed,&handle,&[],&cancel).await.unwrap();
        assert_eq!(client.permissions.lock().len(),7,"authority change and removed allowlist require fresh permission evidence");
    }
}
#[tokio::test]
async fn github_author_id_with_inconsistent_page_login_never_publishes_a_frontier() {
    let (client,context,handle)=history(ForgeKind::Github);
    client.changed_login.store(true,std::sync::atomic::Ordering::SeqCst);
    assert!(issue_events(&client,&context,&handle,&["6".into()],&CancellationToken::new()).await.is_err());
}
