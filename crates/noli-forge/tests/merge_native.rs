//! Controlled native HTTP campaign. This is not live forge or packaged qualification.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::{collections::BTreeMap, sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::Duration};
use noli_forge::{forge_ci, merge, ForgeError, transport::{ActorContext, BearerCredential, ForgeClient, NativeTransport, TransportConfig}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value,json};
use tokio::{io::{AsyncReadExt,AsyncWriteExt},net::TcpListener};
use tokio_util::sync::CancellationToken;
type Result<T,E=Box<dyn std::error::Error+Send+Sync>>=std::result::Result<T,E>;
const HEAD:&str="1111111111111111111111111111111111111111";
const BASE:&str="2222222222222222222222222222222222222222";
const NEXT:&str="3333333333333333333333333333333333333333";
const TOKEN:&str="merge-fixture-secret-182";
#[derive(Clone)]
struct Reply { status:u16,value:Value }
struct Fixture {
    origin:ForgeOrigin, rows:Arc<Mutex<BTreeMap<String,Reply>>>, writes:Arc<Mutex<Vec<(String,Value)>>>,
    rejection:Arc<AtomicUsize>,stop:CancellationToken,
    reads:Arc<Mutex<Vec<String>>>,
    after_read:Arc<Mutex<Option<(String,String,Value)>>>,
    statuses:Arc<Mutex<std::collections::VecDeque<String>>>,
}
impl Drop for Fixture {fn drop(&mut self){self.stop.cancel();}}
impl Fixture {
    async fn start(provider:ForgeKind)->Result<Self>{
        let listener=TcpListener::bind("127.0.0.1:0").await?;
        let base=format!("http://{}",listener.local_addr()?);
        let origin=ForgeOrigin { artifact_registry_base: None, id:ForgeOriginId(base.clone()),provider,web_base:base.clone(),rest_base:format!("{base}/api/{}",if provider==ForgeKind::Github{"v3"}else{"v4"}),graphql_base:Some(format!("{base}/graphql")),ca_policy:None,revision:1 };
        let fixture=Self{origin,rows:Default::default(),writes:Default::default(),rejection:Default::default(),stop:CancellationToken::new(),after_read:Default::default(),statuses:Default::default(),reads:Default::default()};
        fixture.seed();
        let rows=fixture.rows.clone();let writes=fixture.writes.clone();let reject=fixture.rejection.clone();let stop=fixture.stop.clone();
        let after_read=fixture.after_read.clone();let statuses=fixture.statuses.clone();
        let reads=fixture.reads.clone();
        tokio::spawn(async move{loop{
            let socket=tokio::select!{_=stop.cancelled()=>return,s=listener.accept()=>s};
            let Ok((mut socket,_))=socket else{return};let rows=rows.clone();let writes=writes.clone();let reject=reject.clone();
            let after_read=after_read.clone();let statuses=statuses.clone();
            let reads=reads.clone();
            tokio::spawn(async move{
                let mut bytes=Vec::new();let mut buffer=[0_u8;4096];
                let split=loop{let n=socket.read(&mut buffer).await.unwrap_or(0);if n==0||bytes.len()>512*1024{return}bytes.extend_from_slice(&buffer[..n]);if let Some(i)=bytes.windows(4).position(|v|v==b"\r\n\r\n"){break i+4}};
                let header=String::from_utf8_lossy(&bytes[..split]).to_string();
                let mut first=header.lines().next().unwrap().split_ascii_whitespace();let method=first.next().unwrap().to_string();let uri=first.next().unwrap().to_string();let path=uri.split('?').next().unwrap().to_string();
                if !header.contains(&format!("Bearer {TOKEN}")){return}
                let len=header.lines().filter_map(|l|l.split_once(':')).find(|(k,_)|k.eq_ignore_ascii_case("content-length")).and_then(|(_,v)|v.trim().parse::<usize>().ok()).unwrap_or(0);
                while bytes.len()<split+len{let n=socket.read(&mut buffer).await.unwrap_or(0);if n==0{return}bytes.extend_from_slice(&buffer[..n]);}
                let body:Value=serde_json::from_slice(&bytes[split..split+len]).unwrap_or(Value::Null);
                let mutation=method!="GET"&&(path!="/graphql"||body["query"].as_str().is_some_and(|s|s.starts_with("mutation")));
                if !mutation {reads.lock().push(path.clone());}
                let mut reply=if mutation{
                    writes.lock().push((path.clone(),body.clone()));
                    match reject.load(Ordering::SeqCst){
                        1=>Reply{status:403,value:json!({"message":format!("Protected branch rejected merge: {TOKEN}"),"errors":[{"resource":"PullRequest","code":"protected_branch","field":"sha"}]})},
                        2=>return,
                        3=>Reply{status:200,value:json!({"merged":false,"message":format!("Protection changed before merge: {TOKEN}")})},
                        _ if path=="/graphql"=>Reply{status:200,value:json!({"data":{"enqueuePullRequest":{"mergeQueueEntry":{"id":"queue-1","pullRequest":{"id":"review-node","headRefOid":HEAD,"baseRefName":"main"}}}}})},
                        _ if path.contains("/merge_trains/")=>Reply{status:201,value:json!({"id":61,"target_branch":"main","merge_request":{"id":170,"iid":17},"user":{"id":19}})},
                        _ if path.starts_with("/api/v4/")=>Reply{status:200,value:json!({"id":170,"state":"merged","sha":HEAD,"target_branch":"main","merge_commit_sha":NEXT})},
                        _=>Reply{status:200,value:json!({"merged":true,"sha":NEXT})},
                    }
                }else if path=="/graphql"{
                    rows.lock().get(if body["query"].as_str().unwrap_or("").contains("viewerCanUpdate"){ "graphql-review" }else{ "graphql-merge" }).unwrap().clone()
                }else if path.ends_with("/repository/merge_base"){
                    rows.lock().get(if uri.contains(HEAD){"merge-base-head"}else{"merge-base-target"}).unwrap().clone()
                }else{rows.lock().get(&path).cloned().unwrap_or(Reply{status:404,value:json!({"message":format!("Unknown fixture endpoint {path}")})})};
                {
                    let mut change=after_read.lock();
                    if change.as_ref().is_some_and(|(trigger,_,_)|trigger==&path) {
                        let (_,target,value)=change.take().unwrap();
                        rows.lock().insert(target,Reply{status:200,value});
                    }
                }
                if method=="GET" && path.ends_with("/merge_requests/17") {if let Some(status)=statuses.lock().pop_front(){reply.value["detailed_merge_status"]=json!(status);}}
                let body=serde_json::to_vec(&reply.value).unwrap();
                let response=format!("HTTP/1.1 {} Fixture\r\nContent-Type: application/json\r\nX-Request-Id: merge-182\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",reply.status,body.len());
                let _=socket.write_all(response.as_bytes()).await;let _=socket.write_all(&body).await;
            });
        }});
        Ok(fixture)
    }
    fn root(&self)->String{format!("/api/{}/{}",if self.origin.provider==ForgeKind::Github{"v3"}else{"v4"},if self.origin.provider==ForgeKind::Github{"repos/group/repo"}else{"projects/71"})}
    fn review_path(&self)->String{format!("{}/{}/17",self.root(),if self.origin.provider==ForgeKind::Github{"pulls"}else{"merge_requests"})}
    fn set(&self,path:&str,value:Value){self.rows.lock().insert(path.into(),Reply{status:200,value});}
    fn mutate(&self,path:&str,change:impl FnOnce(&mut Value)){change(&mut self.rows.lock().get_mut(path).unwrap().value);}
    fn context(&self)->ForgeCacheContext{
        ForgeCacheContext{repository:ForgeRepositoryRef{origin:self.origin.id.clone(),id:if self.origin.provider==ForgeKind::Github{StableRepositoryId::Github{repository_id:"71".into(),node_id:"repo-node".into()}}else{StableRepositoryId::Gitlab{project_id:"71".into()}}},account:ForgeAccountId("0199d3a0-0000-7000-8000-000000000182".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:None}
    }
    fn handle(&self)->ForgeResourceHandle{let ctx=self.context();ForgeResourceHandle{origin:ctx.repository.origin,account:ctx.account,repository:ctx.repository.id,kind:ForgeResourceKind::Review,resource:if self.origin.provider==ForgeKind::Github{ForgeResourceId::Github{id:"170".into(),node_id:Some("review-node".into()),number:Some("17".into())}}else{ForgeResourceId::Gitlab{id:"170".into(),number:Some("17".into())}},web_url:format!("{}/group/repo/{}17",self.origin.web_base,if self.origin.provider==ForgeKind::Github{"pull/"}else{"-/merge_requests/"})}}
    fn client(&self)->Result<ForgeClient>{Ok(NativeTransport::new(TransportConfig{allow_loopback_http:true,mutation_spacing:Duration::ZERO,requests_per_window:10_000,..Default::default()})?.client(self.origin.clone(),None,ActorContext::Account{id:self.context().account,credential:BearerCredential::new(TOKEN)?})?)}
    fn seed(&self){
        let root=self.root();let base=&self.origin.web_base;let github=self.origin.provider==ForgeKind::Github;
        let user=json!({"id":19,"login":"merge-actor","username":"merge-actor","name":"Merge actor"});
        self.set(&format!("/api/{}/user",if github{"v3"}else{"v4"}),user.clone());
        let project=if github{json!({"id":71,"node_id":"repo-node","full_name":"group/repo","html_url":format!("{base}/group/repo"),"default_branch":"main","permissions":{"push":true},"allow_squash_merge":true,"allow_merge_commit":true,"allow_rebase_merge":true})}else{json!({"id":71,"path_with_namespace":"group/repo","web_url":format!("{base}/group/repo"),"default_branch":"main","only_allow_merge_if_pipeline_succeeds":true,"only_allow_merge_if_all_discussions_are_resolved":true,"merge_method":"merge","squash_option":"default_off","merge_trains_enabled":false,"permissions":{"project_access":{"access_level":40}}})};
        self.set(&root,project.clone());if github{self.set("/api/v3/repositories/71",project);}
        self.set(&format!("{root}/{}main",if github{"branches/"}else{"repository/branches/"}),json!({"name":"main","protected":true,"commit":{"sha":BASE,"id":BASE}}));
        if github{
            self.set("graphql-review",json!({"data":{"node":{"id":"review-node","viewerCanUpdate":true}}}));
            self.set("graphql-merge",json!({"data":{"node":{"id":"review-node","headRefOid":HEAD,"baseRefName":"main","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","reviewDecision":"APPROVED","viewerCanMergeAsAdmin":false,"reviews":{"nodes":[{"id":"review-1","state":"APPROVED","submittedAt":"2026-10-12T10:00:00Z","commit":{"oid":HEAD},"author":{"login":"reviewer"}}],"pageInfo":{"hasPreviousPage":false}},"mergeQueue":null,"mergeQueueEntry":null}}}));
            self.set(&format!("{root}/branches/main/protection"),json!({"required_pull_request_reviews":{"required_approving_review_count":1},"enforce_admins":{"enabled":true}}));
            self.set(&format!("{root}/branches/main/protection/required_status_checks"),json!({"checks":[{"context":"security","app_id":null}]}));self.set(&format!("{root}/rules/branches/main"),json!([]));
            self.set(&format!("{root}/actions/runs"),json!({"workflow_runs":[]}));self.set(&format!("{root}/commits/{HEAD}/check-suites"),json!({"check_suites":[]}));self.set(&format!("{root}/commits/{HEAD}/check-runs"),json!({"check_runs":[]}));
            self.set(&format!("{root}/commits/{HEAD}/statuses"),json!([{"id":90,"context":"security","state":"success","target_url":null}]));
            self.set(&self.review_path(),json!({"id":170,"node_id":"review-node","number":17,"html_url":format!("{base}/group/repo/pull/17"),"title":"Merge fixture","body":"","user":user,"state":"open","draft":false,"head":{"ref":"topic","sha":HEAD,"repo":{"id":71,"node_id":"repo-node"}},"base":{"ref":"main","sha":BASE,"repo":{"id":71,"node_id":"repo-node"}},"requested_reviewers":[],"merged":false,"merge_commit_sha":null,"mergeable":true,"auto_merge":null,"created_at":"2026-10-12T10:00:00Z","updated_at":"2026-10-12T10:00:00Z","merged_at":null,"closed_at":null}));
        }else{
            self.set("graphql-merge",json!({"data":{"project":{"mergeRequest":{"iid":"17","userPermissions":{"canMerge":true}}}}}));
            self.set(&format!("{root}/protected_branches"),json!([{"id":1,"name":"main","allow_force_push":false,"merge_access_levels":[{"access_level":40}]}]));
            self.set(&format!("{}/approval_state",self.review_path()),json!({"rules":[{"id":1,"approvals_required":1,"approved":true,"approved_by":[user.clone()]}]}));
            self.set(&format!("{}/approvals",self.review_path()),json!({"user_can_approve":true,"user_has_approved":false,"approved_by":[]}));
            let run=json!({"id":501,"project_id":71,"sha":HEAD,"ref":"topic","source":"merge_request_event","status":"success","web_url":format!("{base}/group/repo/-/pipelines/501"),"created_at":"2026-10-12T10:00:00Z","updated_at":"2026-10-12T10:00:00Z"});
            self.set(&format!("{root}/pipelines"),json!([run.clone()]));self.set(&format!("{root}/pipelines/501"),run.clone());self.set(&format!("{root}/pipelines/501/jobs"),json!([]));self.set(&format!("{root}/pipelines/501/bridges"),json!([]));
            self.set(&format!("{root}/repository/commits/{HEAD}/statuses"),json!([]));self.set(&format!("{}/status_checks",self.review_path()),json!([{"id":90,"name":"security","status":"passed"}]));
            self.set(&self.review_path(),json!({"id":170,"iid":17,"target_project_id":71,"source_project_id":71,"web_url":format!("{base}/group/repo/-/merge_requests/17"),"title":"Merge fixture","description":"","author":user,"source_branch":"topic","target_branch":"main","sha":HEAD,"diff_refs":{"head_sha":HEAD,"base_sha":BASE,"start_sha":BASE},"reviewers":[],"draft":false,"state":"opened","detailed_merge_status":"mergeable","merge_commit_sha":null,"squash_commit_sha":null,"blocking_discussions_resolved":true,"should_remove_source_branch":false,"merge_when_pipeline_succeeds":false,"head_pipeline":run,"created_at":"2026-10-12T10:00:00Z","updated_at":"2026-10-12T10:00:00Z","merged_at":null,"closed_at":null}));
        }
    }
}
fn action()->ForgeMergeAction{ForgeMergeAction{head_sha:HEAD.into(),target_ref:"main".into(),method:ForgeMergeMethod::Squash,mode:ForgeMergeMode::Merge}}
#[tokio::test]
async fn exact_head_protection_late_admission_and_unknown_outcome()->Result<()>{
    for provider in [ForgeKind::Github,ForgeKind::Gitlab]{
        let f=Fixture::start(provider).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let action=action();let cancel=CancellationToken::new();
        let preview=merge::inspect(&c,&ctx,&h,&action,&cancel).await?;assert!(preview.blockers.is_empty(),"{:?}",preview.blockers);
        let expected=preview.snapshot;
        // Positive control constructs an exact provider intent before any negative mutation.
        let request=merge::prepare(&c,&ctx,&h,&action,&expected,&cancel).await?;assert!(request.is_mutation());assert!(f.writes.lock().is_empty());
        f.mutate(&f.review_path(),|v|if provider==ForgeKind::Github{v["head"]["sha"]=json!(NEXT)}else{v["sha"]=json!(NEXT);v["diff_refs"]["head_sha"]=json!(NEXT)});
        assert!(merge::prepare(&c,&ctx,&h,&action,&expected,&cancel).await.is_err());assert!(f.writes.lock().is_empty());f.seed();
        let stale=if provider==ForgeKind::Github{format!("{}/commits/{HEAD}/statuses",f.root())}else{format!("{}/status_checks",f.review_path())};
        f.mutate(&stale,|v|v[0][if provider==ForgeKind::Github{"state"}else{"status"}]=json!("pending"));
        let blocked=merge::inspect(&c,&ctx,&h,&action,&cancel).await?;assert!(!blocked.blockers.is_empty());assert!(merge::prepare(&c,&ctx,&h,&action,&expected,&cancel).await.is_err());f.seed();
        // Real transport admission invokes late reads. Changing protection in that callback sends zero writes.
        let request=merge::prepare(&c,&ctx,&h,&action,&expected,&cancel).await?;
        let result=c.request_with_before_send(request,&cancel,||async{
            if provider==ForgeKind::Github{f.mutate("graphql-merge",|v|v["data"]["node"]["reviewDecision"]=json!("CHANGES_REQUESTED"));}else{f.mutate("graphql-merge",|v|v["data"]["project"]["mergeRequest"]["userPermissions"]["canMerge"]=json!(false));}
            merge::prepare(&c,&ctx,&h,&action,&expected,&cancel).await.map(|_|())
        }).await;
        assert!(result.is_err());assert!(f.writes.lock().is_empty());f.seed();
        f.rejection.store(1,Ordering::SeqCst);let request=merge::prepare(&c,&ctx,&h,&action,&expected,&cancel).await?;
        let error=c.request_with_before_send(request,&cancel,||async{Ok(())}).await.unwrap_err();
        assert!(matches!(error,ForgeError::PermissionDenied(_)));assert!(error.to_string().contains("Protected branch rejected merge"));assert!(error.to_string().contains("protected_branch"));assert!(!error.to_string().contains(TOKEN));
        assert_eq!(f.writes.lock().len(),1);let sent=f.writes.lock()[0].1.clone();assert_eq!(sent["sha"],HEAD);assert!(sent.get("force").is_none());assert!(sent.get("admin").is_none());
        f.rejection.store(2,Ordering::SeqCst);let request=merge::prepare(&c,&ctx,&h,&action,&expected,&cancel).await?;
        assert!(matches!(c.request_with_before_send(request,&cancel,||async{Ok(())}).await,Err(ForgeError::UnknownOutcome(_))));
        let before=f.writes.lock().len();assert!(matches!(merge::reconcile(&c,&ctx,&h,&expected,&cancel).await?,merge::MergeReconciliation::Unknown(_)));assert_eq!(f.writes.lock().len(),before);
    }
    Ok(())
}

#[tokio::test]
async fn readiness_is_actionless_exact_head_and_never_sends()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let cancel=CancellationToken::new();
        assert!(matches!(merge::readiness(&c,&ctx,&h,HEAD,"main",&cancel).await,ForgeMergeReadiness::Ready{revision,required_approvals:1,..} if revision.head_sha==HEAD && revision.target_ref=="main"));
        assert!(matches!(merge::readiness(&c,&ctx,&h,NEXT,"main",&cancel).await,ForgeMergeReadiness::Unknown{..}));
        assert!(matches!(merge::readiness(&c,&ctx,&h,HEAD,"production",&cancel).await,ForgeMergeReadiness::Unknown{..}));
        if provider==ForgeKind::Github {f.mutate("graphql-merge",|v|v["data"]["node"]["reviewDecision"]=json!("REVIEW_REQUIRED"));}
        else {f.mutate(&format!("{}/approval_state",f.review_path()),|v|v["rules"][0]["approved"]=json!(false));}
        assert!(matches!(merge::readiness(&c,&ctx,&h,HEAD,"main",&cancel).await,ForgeMergeReadiness::Blocked{checks_ready:true,approvals_ready:false,..}));
        f.seed();
        if provider==ForgeKind::Github {f.mutate("graphql-merge",|v|v["data"]["node"]["reviewDecision"]=Value::Null);}
        else {f.mutate(&format!("{}/approval_state",f.review_path()),|v|v["rules"][0]["approved"]=Value::Null);}
        assert!(matches!(merge::readiness(&c,&ctx,&h,HEAD,"main",&cancel).await,ForgeMergeReadiness::Unknown{..}));
        assert!(f.writes.lock().is_empty(),"readiness cannot write, choose a method, grant permission or close");
    }
    Ok(())
}

#[tokio::test]
async fn gitlab_ce_absent_premium_features_keep_native_protection_and_merge()->Result<()> {
    let f=Fixture::start(ForgeKind::Gitlab).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let cancel=CancellationToken::new();let action=action();
    f.set("/api/v4/metadata",json!({"version":"19.3.2","enterprise":false}));
    let configured=merge::inspect(&c,&ctx,&h,&action,&cancel).await?;
    assert_eq!(configured.snapshot.required_approvals,1,"existing approval rules are still captured");
    assert!(configured.snapshot.checks.iter().any(|check|check.name=="security" && check.required==Some(true)));
    for suffix in ["approval_state","status_checks"] {f.rows.lock().remove(&format!("{}/{suffix}",f.review_path()));}
    f.mutate(&f.root(),|v|{v.as_object_mut().unwrap().remove("merge_trains_enabled");});
    let preview=merge::inspect(&c,&ctx,&h,&action,&cancel).await?;
    assert!(preview.blockers.is_empty(),"{:?}",preview.blockers);
    assert_eq!(preview.snapshot.required_approvals,0);
    assert!(preview.snapshot.requirements.complete);
    let original=preview.snapshot;
    f.mutate(&format!("{}/protected_branches",f.root()),|v|v[0]["allow_force_push"]=json!(true));
    let changed=merge::inspect(&c,&ctx,&h,&action,&cancel).await?;
    assert_ne!(original.protection_digest,changed.snapshot.protection_digest,"CE still captures protected branch rules");
    assert!(merge::prepare(&c,&ctx,&h,&action,&original,&cancel).await.is_err());
    f.mutate(&f.root(),|v|v["only_allow_merge_if_all_discussions_are_resolved"]=json!(true));
    f.mutate(&f.review_path(),|v|v["blocking_discussions_resolved"]=json!(false));
    assert!(!merge::inspect(&c,&ctx,&h,&action,&cancel).await?.blockers.is_empty());
    f.mutate(&f.review_path(),|v|v["blocking_discussions_resolved"]=json!(true));
    f.mutate(&f.review_path(),|v|v["head_pipeline"]=Value::Null);
    f.set(&format!("{}/pipelines",f.root()),json!([]));
    assert!(!merge::inspect(&c,&ctx,&h,&action,&cancel).await?.blockers.is_empty(),"a required but absent pipeline still blocks");
    f.mutate(&f.root(),|v|v["only_allow_merge_if_pipeline_succeeds"]=json!(false));
    let preview=merge::inspect(&c,&ctx,&h,&action,&cancel).await?;
    assert!(preview.blockers.is_empty(),"no pipeline is needed when native settings require none: {:?}",preview.blockers);
    let request=merge::prepare(&c,&ctx,&h,&action,&preview.snapshot,&cancel).await?;
    let response=c.request_with_before_send(request,&cancel,||async{Ok(())}).await?;
    assert!(merge::acknowledge(&response,&h,&action)?.merge_sha.is_some());
    assert_eq!(f.writes.lock().len(),1);
    Ok(())
}

#[tokio::test]
async fn gitlab_missing_or_unreadable_configured_features_never_send()->Result<()> {
    let f=Fixture::start(ForgeKind::Gitlab).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let cancel=CancellationToken::new();
    for suffix in ["approval_state","status_checks"] {
        for (enterprise,status) in [(true,404),(false,403)] {
            f.seed();f.set("/api/v4/metadata",json!({"version":"19.3.2","enterprise":enterprise}));
            f.rows.lock().insert(format!("{}/{suffix}",f.review_path()),Reply{status,value:json!({"message":"unavailable"})});
            assert!(!matches!(merge::readiness(&c,&ctx,&h,HEAD,"main",&cancel).await,ForgeMergeReadiness::Ready{..}),"{suffix}: edition={enterprise}, status={status}");
            assert!(merge::inspect(&c,&ctx,&h,&action(),&cancel).await.map_or(true,|p|!p.blockers.is_empty()));
        }
    }
    f.seed();f.set("/api/v4/metadata",json!({"version":"19.3.2","enterprise":false}));
    f.mutate(&format!("{}/approval_state",f.review_path()),|v|v["rules"][0]["approved"]=Value::Null);
    assert!(merge::inspect(&c,&ctx,&h,&action(),&cancel).await.is_err(),"an existing unreadable rule is not an absent feature");
    f.seed();f.rows.lock().remove(&format!("{}/approval_state",f.review_path()));
    f.set("/api/v4/metadata",json!({"version":"19.3.2"}));
    assert!(merge::inspect(&c,&ctx,&h,&action(),&cancel).await.is_err(),"unknown edition cannot establish absence");
    f.seed();f.set("/api/v4/metadata",json!({"version":"19.3.2","enterprise":false}));
    f.rows.lock().insert(format!("{}/protected_branches",f.root()),Reply{status:404,value:json!({"message":"hidden branch rules"})});
    assert!(merge::inspect(&c,&ctx,&h,&action(),&cancel).await.is_err(),"CE does not waive unreadable branch protection");
    f.seed();f.mutate(&f.root(),|v|v["merge_trains_enabled"]=json!(true));
    f.rows.lock().insert(format!("{}/merge_trains/merge_requests/17",f.root()),Reply{status:403,value:json!({"message":"hidden train"})});
    assert!(merge::inspect(&c,&ctx,&h,&action(),&cancel).await.is_err(),"configured trains still require readable evidence");
    assert!(f.writes.lock().is_empty());
    Ok(())
}

#[tokio::test]
async fn queue_and_train_are_separate_exact_single_sends()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let cancel=CancellationToken::new();
        if provider==ForgeKind::Github {f.mutate("graphql-merge",|v|v["data"]["node"]["mergeQueue"]=json!({"configuration":{"mergeMethod":"SQUASH"}}));}
        else {f.mutate(&f.root(),|v|v["merge_trains_enabled"]=json!(true));}
        assert!(!merge::inspect(&c,&ctx,&h,&action(),&cancel).await?.blockers.is_empty());
        let enqueue=ForgeMergeAction{mode:ForgeMergeMode::Enqueue,..action()};
        let preview=merge::inspect(&c,&ctx,&h,&enqueue,&cancel).await?;assert!(preview.blockers.is_empty(),"{:?}",preview.blockers);
        let request=merge::prepare(&c,&ctx,&h,&enqueue,&preview.snapshot,&cancel).await?;
        let response=c.request_with_before_send(request,&cancel,||async{Ok(())}).await?;
        let receipt=merge::acknowledge(&response,&h,&enqueue)?;assert_eq!(receipt.mode,ForgeMergeMode::Enqueue);assert!(receipt.merge_sha.is_none());assert!(receipt.queue_entry_id.is_some());
        let writes=f.writes.lock();assert_eq!(writes.len(),1);let (path,body)=&writes[0];
        if provider==ForgeKind::Github {assert_eq!(path,"/graphql");assert_eq!(body["variables"]["input"]["expectedHeadOid"],HEAD);assert_eq!(body["variables"]["input"]["jump"],false);}
        else {assert!(path.ends_with("/merge_trains/merge_requests/17"));assert_eq!(body["sha"],HEAD);assert_eq!(body["auto_merge"],false);}
    }
    Ok(())
}

#[tokio::test]
async fn github_http_success_with_protected_rejection_is_not_success()->Result<()> {
    let f=Fixture::start(ForgeKind::Github).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let cancel=CancellationToken::new();let action=action();
    let preview=merge::inspect(&c,&ctx,&h,&action,&cancel).await?;
    let request=merge::prepare(&c,&ctx,&h,&action,&preview.snapshot,&cancel).await?;
    f.rejection.store(3,Ordering::SeqCst);
    let error=c.request_with_before_send(request,&cancel,||async{Ok(())}).await.unwrap_err();
    assert!(matches!(error,ForgeError::Conflict(_)));assert!(error.to_string().contains("Protection changed before merge"));assert!(!error.to_string().contains(TOKEN));assert_eq!(f.writes.lock().len(),1);
    Ok(())
}

#[tokio::test]
async fn synthetic_ci_requires_both_approved_head_and_target_ancestry()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let cancel=CancellationToken::new();let root=f.root();
        if provider==ForgeKind::Github {
            f.mutate("graphql-merge",|v|{v["data"]["node"]["mergeQueue"]=json!({"configuration":{"mergeMethod":"SQUASH"}});v["data"]["node"]["mergeQueueEntry"]=json!({"id":"queue-1","headCommit":{"oid":NEXT},"baseCommit":{"oid":BASE},"pullRequest":{"id":"review-node","headRefOid":HEAD,"baseRefName":"main"}});});
            let run=json!({"id":501,"repository":{"id":71},"run_attempt":1,"head_sha":NEXT,"head_branch":"gh-readonly-queue/main/pr-17","event":"merge_group","status":"completed","conclusion":"success","html_url":format!("{}/group/repo/actions/runs/501",f.origin.web_base),"created_at":"2026-10-12T10:00:00Z","updated_at":"2026-10-12T10:00:00Z"});
            f.set(&format!("{root}/actions/runs"),json!({"workflow_runs":[run.clone()]}));f.set(&format!("{root}/actions/runs/501"),run);f.set(&format!("{root}/actions/runs/501/attempts/1/jobs"),json!({"jobs":[]}));
            f.set(&format!("{root}/commits/{NEXT}/check-suites"),json!({"check_suites":[]}));f.set(&format!("{root}/commits/{NEXT}/check-runs"),json!({"check_runs":[]}));f.set(&format!("{root}/commits/{NEXT}/statuses"),json!([{"id":91,"context":"security","state":"success"}]));
            f.set(&format!("{root}/compare/{HEAD}...{NEXT}"),json!({"merge_base_commit":{"sha":HEAD}}));f.set(&format!("{root}/compare/{BASE}...{NEXT}"),json!({"merge_base_commit":{"sha":BASE}}));
        }else{
            let run=json!({"id":501,"project_id":71,"sha":NEXT,"ref":"refs/merge-requests/17/merge","source":"merge_request_event","status":"success","web_url":format!("{}/group/repo/-/pipelines/501",f.origin.web_base),"created_at":"2026-10-12T10:00:00Z","updated_at":"2026-10-12T10:00:00Z"});
            f.set(&format!("{root}/pipelines"),json!([run.clone()]));f.set(&format!("{root}/pipelines/501"),run.clone());f.mutate(&f.review_path(),|v|v["head_pipeline"]=run);
            f.set(&format!("{root}/repository/commits/{NEXT}/statuses"),json!([]));f.set("merge-base-head",json!({"id":HEAD}));f.set("merge-base-target",json!({"id":BASE}));
        }
        let preview=merge::inspect(&c,&ctx,&h,&action(),&cancel).await?;assert_eq!(preview.snapshot.synthetic.as_ref().map(|s|s.sha.as_str()),Some(NEXT));
        if provider==ForgeKind::Gitlab {
            assert!(preview.blockers.is_empty(),"{:?}",preview.blockers);
            assert!(preview.snapshot.checks.iter().any(|check|check.kind==ForgeCiCheckKind::ExternalStatus && check.sha==HEAD));
        }
        if provider==ForgeKind::Github {f.set(&format!("{root}/compare/{BASE}...{NEXT}"),json!({"merge_base_commit":{"sha":HEAD}}));}
        else {f.set("merge-base-target",json!({"id":HEAD}));}
        assert!(merge::inspect(&c,&ctx,&h,&action(),&cancel).await.is_err());assert!(f.writes.lock().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn old_green_and_unknown_requirements_never_authorize_current_head()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let cancel=CancellationToken::new();let root=f.root();
        let approved=merge::inspect(&c,&ctx,&h,&action(),&cancel).await?.snapshot;
        if provider==ForgeKind::Github {
            f.set(&format!("{root}/commits/{HEAD}/statuses"),json!([]));
            f.set(&format!("{root}/commits/{NEXT}/statuses"),json!([{"id":99,"context":"security","state":"success"}]));
        }else{
            f.mutate(&f.review_path(),|v|v["head_pipeline"]["sha"]=json!(NEXT));
            f.mutate(&format!("{root}/pipelines/501"),|v|v["sha"]=json!(NEXT));
        }
        assert!(merge::prepare(&c,&ctx,&h,&action(),&approved,&cancel).await.is_err());
        f.seed();
        let path=if provider==ForgeKind::Github {format!("{root}/branches/main/protection/required_status_checks")}else{format!("{}/status_checks",f.review_path())};
        f.rows.lock().insert(path,Reply{status:403,value:json!({"message":"Required check policy is not visible"})});
        assert!(merge::prepare(&c,&ctx,&h,&action(),&approved,&cancel).await.is_err());
        assert!(!matches!(merge::readiness(&c,&ctx,&h,HEAD,"main",&cancel).await,ForgeMergeReadiness::Ready{..}));
        assert!(f.writes.lock().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn incomplete_protection_is_unknown_and_never_authorizes_merge()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let cancel=CancellationToken::new();
        let approved=merge::inspect(&c,&ctx,&h,&action(),&cancel).await?.snapshot;
        if provider==ForgeKind::Github {f.mutate("graphql-merge",|v|v["data"]["node"]["reviews"]["nodes"]=Value::Null);}
        else {f.mutate(&f.root(),|v|v.as_object_mut().unwrap().remove("only_allow_merge_if_all_discussions_are_resolved").map(|_|()).unwrap());}
        assert!(matches!(merge::readiness(&c,&ctx,&h,HEAD,"main",&cancel).await,ForgeMergeReadiness::Unknown{..}));
        assert!(merge::prepare(&c,&ctx,&h,&action(),&approved,&cancel).await.is_err());
        assert!(f.writes.lock().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn review_changes_during_ci_read_are_reobserved_before_admission()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let ctx=f.context();let h=f.handle();let cancel=CancellationToken::new();
        let approved=merge::inspect(&c,&ctx,&h,&action(),&cancel).await?.snapshot;
        let path=f.review_path();
        let mut changed=f.rows.lock().get(&path).unwrap().value.clone();
        if provider==ForgeKind::Github {changed["draft"]=json!(true);}
        else {changed["blocking_discussions_resolved"]=json!(false);}
        let trigger=if provider==ForgeKind::Github {format!("{}/commits/{HEAD}/statuses",f.root())}else{format!("{path}/status_checks")};
        *f.after_read.lock()=Some((trigger,path,changed));
        assert!(merge::prepare(&c,&ctx,&h,&action(),&approved,&cancel).await.is_err());
        assert!(f.after_read.lock().is_none(),"the state change must occur inside the CI read");
        assert!(f.writes.lock().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn merge_timestamp_churn_preserves_semantic_approval()->Result<()> {
    for provider in [ForgeKind::Gitlab,ForgeKind::Github] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let cancel=CancellationToken::new();
        let expected=merge::inspect(&c,&f.context(),&f.handle(),&action(),&cancel).await?.snapshot;
        f.mutate(&f.review_path(),|v|v["updated_at"]=json!("2026-10-12T11:00:00Z"));
        if provider==ForgeKind::Gitlab {
            f.mutate(&format!("{}/pipelines/501",f.root()),|v|{v["updated_at"]=json!("2026-10-12T11:00:00Z");});
            f.mutate(&format!("{}/approval_state",f.review_path()),|v|{v["rules"][0]["approved_by"][0]["name"]=json!("Renamed reviewer");v["rules"][0]["approved_by"][0]["approved_at"]=json!("2026-10-12T11:00:00Z");});
        } else {
            f.mutate("graphql-merge",|v|v["data"]["node"]["reviews"]["nodes"][0]["submittedAt"]=json!("2026-10-12T11:00:00Z"));
        }
        merge::prepare(&c,&f.context(),&f.handle(),&action(),&expected,&cancel).await?;
        for field in ["head","target","protection","approval"] {
            f.seed();
            match field {
                "head"=>f.mutate(&f.review_path(),|v|if provider==ForgeKind::Github{v["head"]["sha"]=json!(NEXT)}else{v["sha"]=json!(NEXT);v["diff_refs"]["head_sha"]=json!(NEXT)}),
                "target"=>f.mutate(&format!("{}/{}main",f.root(),if provider==ForgeKind::Github{"branches/"}else{"repository/branches/"}),|v|{v["commit"]["sha"]=json!(NEXT);v["commit"]["id"]=json!(NEXT);}),
                "protection"=>if provider==ForgeKind::Github {f.mutate(&format!("{}/branches/main/protection",f.root()),|v|v["enforce_admins"]["enabled"]=json!(false));}else{f.mutate(&format!("{}/protected_branches",f.root()),|v|v[0]["allow_force_push"]=json!(true));},
                _=>if provider==ForgeKind::Github {f.mutate("graphql-merge",|v|v["data"]["node"]["reviewDecision"]=json!("CHANGES_REQUESTED"));}else{f.mutate(&format!("{}/approval_state",f.review_path()),|v|v["rules"][0]["approved"]=json!(false));},
            }
            assert!(matches!(merge::prepare(&c,&f.context(),&f.handle(),&action(),&expected,&cancel).await,Err(ForgeError::Conflict(_))),"{provider:?}: {field}");
        }
        assert!(f.writes.lock().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn gitlab_transient_mergeability_is_reread_with_a_bound()->Result<()> {
    let f=Fixture::start(ForgeKind::Gitlab).await?;let c=f.client()?;let cancel=CancellationToken::new();
    let expected=merge::inspect(&c,&f.context(),&f.handle(),&action(),&cancel).await?.snapshot;
    *f.statuses.lock()=["mergeable","checking","checking","mergeable"].map(Into::into).into();
    merge::prepare(&c,&f.context(),&f.handle(),&action(),&expected,&cancel).await?;
    f.mutate(&f.review_path(),|v|v["detailed_merge_status"]=json!("approvals_syncing"));
    let error=tokio::time::timeout(Duration::from_secs(5),merge::prepare(&c,&f.context(),&f.handle(),&action(),&expected,&cancel)).await?.unwrap_err();
    assert!(error.to_string().contains("still calculating"),"{error}");
    assert!(matches!(error,ForgeError::MergeState(merge::MergeState::Calculating)));
    assert!(f.writes.lock().is_empty());
    Ok(())
}

#[tokio::test]
async fn github_changes_requested_after_approval_refuse_a_merge_without_required_reviews()->Result<()> {
    let f=Fixture::start(ForgeKind::Github).await?;let c=f.client()?;let cancel=CancellationToken::new();
    // Without required reviews GitHub reports no review decision at all.
    f.mutate(&format!("{}/branches/main/protection",f.root()),|v|v["required_pull_request_reviews"]=Value::Null);
    f.mutate("graphql-merge",|v|v["data"]["node"]["reviewDecision"]=Value::Null);
    let expected=merge::inspect(&c,&f.context(),&f.handle(),&action(),&cancel).await?.snapshot;
    let review=|id:&str,state:&str,at:&str|json!({"id":id,"state":state,"submittedAt":at,"commit":{"oid":HEAD},"author":{"login":"other"}});
    f.mutate("graphql-merge",|v|v["data"]["node"]["reviews"]["nodes"].as_array_mut().unwrap().push(review("review-2","COMMENTED","2026-10-12T11:00:00Z")));
    merge::prepare(&c,&f.context(),&f.handle(),&action(),&expected,&cancel).await?;
    f.mutate("graphql-merge",|v|v["data"]["node"]["reviews"]["nodes"].as_array_mut().unwrap().push(review("review-3","CHANGES_REQUESTED","2026-10-12T11:05:00Z")));
    assert!(matches!(merge::prepare(&c,&f.context(),&f.handle(),&action(),&expected,&cancel).await,Err(ForgeError::Conflict(_))),"changes requested after approval must refuse the approved merge");
    f.mutate("graphql-merge",|v|v["data"]["node"]["reviews"]["nodes"].as_array_mut().unwrap().push(review("review-4","APPROVED","2026-10-12T11:10:00Z")));
    merge::prepare(&c,&f.context(),&f.handle(),&action(),&expected,&cancel).await?;
    assert!(f.writes.lock().is_empty());
    Ok(())
}

#[tokio::test]
async fn github_ruleset_only_branch_merges_when_classic_protection_is_forbidden()->Result<()> {
    let f=Fixture::start(ForgeKind::Github).await?;let c=f.client()?;let cancel=CancellationToken::new();let action=action();let root=f.root();
    // Ruleset-only target: `protected` is true, classic protection is disabled and its endpoints refuse non-admin tokens.
    f.mutate(&format!("{root}/branches/main"),|v|v["protection"]=json!({"enabled":false,"required_status_checks":{"checks":[],"contexts":[],"enforcement_level":"off"}}));
    for path in ["protection","protection/required_status_checks"] {f.rows.lock().insert(format!("{root}/branches/main/{path}"),Reply{status:403,value:json!({"message":"Resource not accessible by integration"})});}
    f.set(&format!("{root}/rules/branches/main"),json!([{"type":"deletion"},{"type":"non_fast_forward"},{"type":"pull_request","parameters":{"required_approving_review_count":0}}]));
    let approved=merge::inspect(&c,&f.context(),&f.handle(),&action,&cancel).await?;
    assert!(approved.blockers.is_empty(),"{:?}",approved.blockers);
    let intent=merge::admission_intent(&c,&f.context(),&f.handle(),&action,&approved.snapshot,&cancel).await?;
    c.request_with_before_send(intent,&cancel,||async {merge::prepare(&c,&f.context(),&f.handle(),&action,&approved.snapshot,&cancel).await.map(|_|())}).await?;
    assert_eq!(f.writes.lock().len(),1);
    // A rule Noli cannot qualify (required workflows) never proves that no CI is required.
    f.set(&format!("{root}/rules/branches/main"),json!([{"type":"workflows","parameters":{"workflows":[]}}]));
    let request=ForgeCiRequest{selection:ForgeCiSelection{review:Some(f.handle()),..Default::default()},include_retried:false,offline:false};
    assert_eq!(forge_ci::read(&c,&f.context(),&request,&cancel).await?.summary,None);
    // Classic protection that is enabled but unreadable still refuses.
    f.mutate(&format!("{root}/branches/main"),|v|v["protection"]["enabled"]=json!(true));
    assert!(merge::inspect(&c,&f.context(),&f.handle(),&action,&cancel).await.is_err());
    // Classic protection without required checks 404s that endpoint; checks enforcement "off" means none are required.
    f.set(&format!("{root}/rules/branches/main"),json!([]));
    f.mutate(&format!("{root}/branches/main"),|v|v["protection"]["required_status_checks"]["enforcement_level"]=json!("off"));
    f.rows.lock().insert(format!("{root}/branches/main/protection/required_status_checks"),Reply{status:404,value:json!({"message":"Required status checks not enabled"})});
    let ci=forge_ci::read(&c,&f.context(),&request,&cancel).await?;
    assert!(ci.requirements.complete);assert_eq!(ci.requirements.pipeline_required,Some(false));
    Ok(())
}

#[tokio::test]
async fn terminal_review_states_stop_before_ci_and_protection()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let cancel=CancellationToken::new();
        for (state,draft,expected) in [("merged",false,merge::MergeState::Merged),("closed",false,merge::MergeState::Closed),(if provider==ForgeKind::Github {"open"} else {"opened"},true,merge::MergeState::Draft),("unrecognized",false,merge::MergeState::Unknown)] {
            f.seed();f.reads.lock().clear();
            f.mutate(&f.review_path(),|v|{v["state"]=json!(if provider==ForgeKind::Github && state=="merged" {"closed"} else {state});v["draft"]=json!(draft);if provider==ForgeKind::Github {v["merged"]=json!(state=="merged");}else{v["detailed_merge_status"]=json!("checking");}});
            let error=merge::inspect(&c,&f.context(),&f.handle(),&action(),&cancel).await.unwrap_err();
            assert!(matches!(error,ForgeError::MergeState(actual) if actual==expected),"{provider:?}: {error}");
            assert!(!error.to_string().contains("Open this review"));
            assert_eq!(f.reads.lock().len(),2,"terminal observations only resolve repository and review");
        }
        assert!(f.writes.lock().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn gitlab_native_proposal_and_final_send_stay_below_actor_budget()->Result<()> {
    for community in [false,true] {
        let f=Fixture::start(ForgeKind::Gitlab).await?;let c=f.client()?;let cancel=CancellationToken::new();let action=action();
        if community {
            f.set("/api/v4/metadata",json!({"enterprise":false,"version":"19.3.2"}));
            for suffix in ["approval_state","status_checks"] {f.rows.lock().remove(&format!("{}/{suffix}",f.review_path()));}
            f.mutate(&f.root(),|v|{v.as_object_mut().unwrap().remove("merge_trains_enabled");});
        }
        let approved=merge::inspect(&c,&f.context(),&f.handle(),&action,&cancel).await?;
        assert!(approved.blockers.is_empty(),"{:?}",approved.blockers);
        let intent=merge::admission_intent(&c,&f.context(),&f.handle(),&action,&approved.snapshot,&cancel).await?;
        let response=c.request_with_before_send(intent,&cancel,||async {
            merge::prepare(&c,&f.context(),&f.handle(),&action,&approved.snapshot,&cancel).await.map(|_|())
        }).await?;
        assert!(merge::acknowledge(&response,&f.handle(),&action)?.merge_sha.is_some());
        let requests=f.reads.lock().len()+f.writes.lock().len();
        assert!(requests<=42,"community={community}: proposal and final send used {requests} requests");
        assert_eq!(f.writes.lock().len(),1);
    }
    Ok(())
}

#[tokio::test]
async fn changed_evidence_inside_ci_fence_never_reaches_final_send()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let cancel=CancellationToken::new();let action=action();
        let approved=merge::inspect(&c,&f.context(),&f.handle(),&action,&cancel).await?.snapshot;
        for field in ["head","target","permissions","protection","approval","required_ci"] {
            f.seed();
            let intent=merge::admission_intent(&c,&f.context(),&f.handle(),&action,&approved,&cancel).await?;
            let root=f.root();let review=f.review_path();
            let path=match field {
                "head"=>review.clone(),
                "target"=>format!("{root}/{}main",if provider==ForgeKind::Github {"branches/"} else {"repository/branches/"}),
                "permissions"=>if provider==ForgeKind::Github {"/api/v3/repositories/71".into()} else {"graphql-merge".into()},
                "protection"=>if provider==ForgeKind::Github {format!("{root}/branches/main/protection")} else {format!("{root}/protected_branches")},
                "approval"=>if provider==ForgeKind::Github {"graphql-merge".into()} else {format!("{review}/approval_state")},
                _=>if provider==ForgeKind::Github {format!("{root}/branches/main/protection/required_status_checks")} else {root.clone()},
            };
            let mut value=f.rows.lock().get(&path).unwrap().value.clone();
            match field {
                "head"=>if provider==ForgeKind::Github {value["head"]["sha"]=json!(NEXT);} else {value["sha"]=json!(NEXT);value["diff_refs"]["head_sha"]=json!(NEXT);},
                "target"=>{value["commit"]["id"]=json!(NEXT);value["commit"]["sha"]=json!(NEXT);},
                "permissions"=>if provider==ForgeKind::Github {value["permissions"]["push"]=json!(false);} else {value["data"]["project"]["mergeRequest"]["userPermissions"]["canMerge"]=json!(false);},
                "protection"=>if provider==ForgeKind::Github {value["enforce_admins"]["enabled"]=json!(false);} else {value[0]["allow_force_push"]=json!(true);},
                "approval"=>if provider==ForgeKind::Github {value["data"]["node"]["reviewDecision"]=json!("CHANGES_REQUESTED");} else {value["rules"][0]["approved"]=json!(false);},
                _=>if provider==ForgeKind::Github {value["checks"].as_array_mut().unwrap().push(json!({"context":"new-required","app_id":null}));} else {value["only_allow_merge_if_pipeline_succeeds"]=json!(false);},
            }
            // Change requirements before their CI read, all other evidence after it.
            let trigger=if field=="required_ci" {
                if provider==ForgeKind::Github {format!("{root}/commits/{HEAD}/statuses")} else {format!("{root}/repository/commits/{HEAD}/statuses")}
            }else if provider==ForgeKind::Github {format!("{root}/commits/{HEAD}/statuses")} else {format!("{review}/status_checks")};
            *f.after_read.lock()=Some((trigger,path,value));
            let result=c.request_with_before_send(intent,&cancel,||async {
                merge::prepare(&c,&f.context(),&f.handle(),&action,&approved,&cancel).await.map(|_|())
            }).await;
            assert!(result.is_err(),"{provider:?}: {field}");
            assert!(f.after_read.lock().is_none(),"{provider:?}: {field} mutation was not exercised");
            assert!(f.writes.lock().is_empty(),"{provider:?}: {field}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn gitlab_unknown_draft_and_provider_blockers_remain_distinct()->Result<()> {
    let f=Fixture::start(ForgeKind::Gitlab).await?;let c=f.client()?;let cancel=CancellationToken::new();
    f.mutate(&f.review_path(),|v|v["draft"]=Value::Null);
    let error=merge::inspect(&c,&f.context(),&f.handle(),&action(),&cancel).await.unwrap_err();
    assert!(matches!(error,ForgeError::MergeState(merge::MergeState::Unknown)));
    assert_eq!(f.reads.lock().len(),2);
    for (status,message) in [("conflict","merge conflicts"),("ci_still_running","pipeline is still running"),("not_approved","approvals have not passed"),("unrecognized-provider-value","unrecognized merge protection status")] {
        f.seed();f.mutate(&f.review_path(),|v|v["detailed_merge_status"]=json!(status));
        let observed=merge::inspect(&c,&f.context(),&f.handle(),&action(),&cancel).await?;
        assert!(observed.blockers.iter().any(|reason|reason.contains(message)),"{status}: {:?}",observed.blockers);
        assert!(merge::prepare(&c,&f.context(),&f.handle(),&action(),&observed.snapshot,&cancel).await.is_err());
    }
    assert!(f.writes.lock().is_empty());
    Ok(())
}

#[tokio::test]
async fn gitlab_pipeline_replacement_inside_ci_fence_never_sends()->Result<()> {
    let f=Fixture::start(ForgeKind::Gitlab).await?;let c=f.client()?;let cancel=CancellationToken::new();let action=action();
    let approved=merge::inspect(&c,&f.context(),&f.handle(),&action,&cancel).await?.snapshot;
    let intent=merge::admission_intent(&c,&f.context(),&f.handle(),&action,&approved,&cancel).await?;
    let path=f.review_path();let mut replacement=f.rows.lock().get(&path).unwrap().value.clone();
    replacement["head_pipeline"]["id"]=json!(502);
    *f.after_read.lock()=Some((format!("{path}/status_checks"),path,replacement));
    let result=c.request_with_before_send(intent,&cancel,||async {
        merge::prepare(&c,&f.context(),&f.handle(),&action,&approved,&cancel).await.map(|_|())
    }).await;
    assert!(matches!(result,Err(ForgeError::Conflict(_))));
    assert!(f.after_read.lock().is_none());
    assert!(f.writes.lock().is_empty());
    Ok(())
}

#[tokio::test]
async fn terminal_change_during_final_ci_fence_returns_typed_state_without_sending()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let c=f.client()?;let cancel=CancellationToken::new();let action=action();
        let approved=merge::inspect(&c,&f.context(),&f.handle(),&action,&cancel).await?.snapshot;
        for expected in [merge::MergeState::Merged,merge::MergeState::Closed,merge::MergeState::Draft] {
            f.seed();
            let intent=merge::admission_intent(&c,&f.context(),&f.handle(),&action,&approved,&cancel).await?;
            let path=f.review_path();let mut value=f.rows.lock().get(&path).unwrap().value.clone();
            match expected {
                merge::MergeState::Merged=>if provider==ForgeKind::Github {value["merged"]=json!(true);value["state"]=json!("closed");}else{value["state"]=json!("merged");},
                merge::MergeState::Closed=>value["state"]=json!("closed"),
                merge::MergeState::Draft=>value["draft"]=json!(true),
                _=>unreachable!(),
            }
            let trigger=if provider==ForgeKind::Github {format!("{}/commits/{HEAD}/statuses",f.root())}else{format!("{path}/status_checks")};
            *f.after_read.lock()=Some((trigger,path,value));
            let result=c.request_with_before_send(intent,&cancel,||async {
                merge::prepare(&c,&f.context(),&f.handle(),&action,&approved,&cancel).await.map(|_|())
            }).await;
            assert!(matches!(result,Err(ForgeError::MergeState(actual)) if actual==expected),"{provider:?}: {result:?}");
            assert!(f.after_read.lock().is_none());
            assert!(f.writes.lock().is_empty());
        }
    }
    Ok(())
}
