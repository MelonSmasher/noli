#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Disposable TLS providers exercise native requests, never installed CLI tools.
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use noli_forge::{metadata, mutations, ForgeError, transport::{ActorContext, BearerCredential, CaTrust, ForgeClient, NativeTransport, TransportConfig}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use tokio_rustls::{rustls,TlsAcceptor};
use tokio_util::sync::CancellationToken;
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const ACCOUNT: &str = "019a12a0-0000-7000-8000-000000000255";
const TOKEN: &str = "metadata-disposable-native-token";
const UPDATED: &str = "2026-10-17T10:00:00Z";
#[derive(Default)]
struct State {
    labels: BTreeMap<String,Vec<Value>>, milestones: BTreeMap<String,Vec<Value>>, iterations: Vec<Value>,
    effects: usize, denied: bool, unreadable: bool, bad_continuation: bool, wrong_owner: bool,
    requests: Vec<(String,String,Value)>,
}
struct Fixture {origin:ForgeOrigin,trust:CaTrust,state:Arc<Mutex<State>>,stop:CancellationToken}
impl Drop for Fixture {fn drop(&mut self) {self.stop.cancel();}}
fn label(id:u64,name:&str,project:bool) -> Value {json!({"id":id,"name":name,"color":"#aabbcc","description":"Original label","priority":null,"archived":false,"is_project_label":project})}
fn milestone(id:u64,github:bool,base:&str,scope:&str) -> Value {
    let mut value = json!({"id":id,"title":"Original milestone","description":"Description","state":if github {"open"} else {"active"},"updated_at":UPDATED,"start_date":null,"due_date":null,"due_on":null,"number":7,"iid":7,"html_url":format!("{base}/team/repo/milestone/7"),"web_url":format!("{base}/team/repo/-/milestones/7")});
    value[if scope.starts_with("groups/") {"group_id"} else {"project_id"}] = json!(scope.split('/').nth(1).unwrap().parse::<u64>().unwrap()); value
}
fn route(state:&mut State,gh:bool,method:&str,target:&str,body:&Value,base:&str) -> (u16,Value,String) {
    let url = url::Url::parse(&format!("{base}{target}")).unwrap();
    let path = url.path().splitn(4,'/').nth(3).unwrap_or("");
    let parts:Vec<_> = path.split('/').collect();
    let query:BTreeMap<_,_> = url.query_pairs().map(|(k,v)|(k.into_owned(),v.into_owned())).collect();
    state.requests.push((method.into(),path.into(),body.clone()));
    let result = |value| (200,value,String::new());
    if parts.len() == 2 && matches!(parts[0],"repositories" | "projects") || path == "repos/team/source" {
        let id = parts[1].parse::<u64>().unwrap_or(18); let repo = if id == 17 {"repo"} else {"source"};
        return result(if gh {json!({"id":id,"node_id":format!("R_{id}"),"full_name":format!("team/{repo}"),"html_url":format!("{base}/team/{repo}"),"archived":false,"permissions":{"triage":!state.denied}})} else {json!({"id":id,"path_with_namespace":format!("team/{repo}"),"web_url":format!("{base}/team/{repo}"),"namespace":{"id":5,"kind":"group"},"archived":false,"permissions":{"project_access":{"access_level":if state.denied {10} else {15}}}})});
    }
    if parts.len() == 2 && parts[0] == "groups" {
        let id = parts[1].parse::<u64>().unwrap(); return result(json!({"id":id,"parent_id":if id == 5 {Some(4)} else {None::<u64>}}));
    }
    if parts.len() == 5 && parts[0] == "groups" && parts[2] == "members" && parts[3] == "all" {return result(json!({"id":19,"access_level":if state.denied {10} else {15}}));}
    if state.unreadable {return (403,json!({"message":"Native permission denied"}),String::new());}
    let (scope,kind,index) = if gh && parts.len() >= 4 && parts[0] == "repos" {(format!("projects/{}",if parts[2] == "repo" {17} else {18}),parts[3],4)} else if parts.len() >= 3 {(format!("{}/{}",parts[0],parts[1]),parts[2],3)} else {return (404,json!({}),String::new());};
    let entry = parts.get(index).map(|v| percent_encoding::percent_decode_str(v).decode_utf8_lossy().to_string());
    if method == "GET" {
        let mut values = match kind {"labels"=>state.labels.get(&scope).cloned().unwrap_or_default(),"milestones"=>state.milestones.get(&scope).cloned().unwrap_or_default(),"iterations"=>state.iterations.clone(),_=>return (404,json!({}),String::new())};
        let inherited = query.get(if kind == "labels" {"include_ancestor_groups"} else {"include_ancestors"}).is_some_and(|v| v == "true");
        if inherited && !gh && kind != "iterations" {for group in ["groups/5","groups/4"] {if group != scope {values.extend(if kind == "labels" {state.labels.get(group)} else {state.milestones.get(group)}.cloned().unwrap_or_default());}}}
        if kind == "iterations" && scope == "groups/5" && !inherited {values.retain(|v| v["group_id"] == 5);}
        if state.wrong_owner && kind == "milestones" {for v in &mut values {v["project_id"] = json!(99);v.as_object_mut().unwrap().remove("group_id");}}
        if let Some(entry) = entry {return values.into_iter().find(|v| if kind == "labels" {v["name"] == entry || v["id"].as_u64().is_some_and(|id|id.to_string()==entry)} else {v[if gh {"number"} else {"id"}].as_u64().is_some_and(|id|id.to_string()==entry)}).map(result).unwrap_or((404,json!({}),String::new()));}
        if let Some(filter) = query.get("state") {if kind == "milestones" && filter != "all" {values.retain(|v| v["state"] == *filter);}}
        let page = query.get("page").and_then(|v|v.parse::<usize>().ok()).unwrap_or(1);let size = query.get("per_page").and_then(|v|v.parse::<usize>().ok()).unwrap_or(50);
        let total = values.len(); let values:Vec<_> = values.into_iter().skip((page-1)*size).take(size).collect();
        let header = if state.bad_continuation {format!("Link: <{base}/api/{}/projects/99/labels?page={}&per_page={size}>; rel=\"next\"\r\n",if gh {"v3"} else {"v4"},page+1)} else {format!("X-Next-Page: {}\r\n",if page*size < total {(page+1).to_string()} else {String::new()})};
        return (200,json!(values),header);
    }
    if state.denied {return (403,json!({}),String::new());}
    let next = 1000 + state.effects as u64;
    let values = if kind == "labels" {state.labels.entry(scope.clone()).or_default()} else if kind == "milestones" {state.milestones.entry(scope.clone()).or_default()} else {return (404,json!({}),String::new());};
    let position = entry.as_ref().and_then(|entry| values.iter().position(|v| if kind == "labels" && gh {v["name"] == *entry} else {v[if gh && kind == "milestones" {"number"} else {"id"}].as_u64().is_some_and(|id|id.to_string()==*entry)}));
    if method == "DELETE" {let Some(position)=position else{return (404,json!({}),String::new());}; values.remove(position);state.effects += 1;return (204,Value::Null,String::new());}
    let editing = matches!(method,"PUT" | "PATCH");
    if editing && position.is_none() {return (404,json!({}),String::new());}
    if kind == "labels" {
        let name = body[if editing {"new_name"} else {"name"}].as_str().unwrap();
        let mut value = if let Some(position)=position {values[position].clone()} else {label(next,name,scope.starts_with("projects/"))};
        value["name"]=json!(name);value["color"]=body["color"].clone();value["description"]=body["description"].clone();
        if let Some(priority)=body.get("priority") {value["priority"]=priority.clone();}
        if let Some(position)=position {values[position]=value.clone();} else {values.push(value.clone());}state.effects += 1;return result(value);
    }
    let mut value = if let Some(position)=position {values[position].clone()} else {milestone(next,gh,base,&scope)};
    for key in ["title","description"] {value[key]=body[key].clone();}
    for key in if gh {vec!["due_on"]} else {vec!["due_date","start_date"]} {value[key]=if body[key] == "" {Value::Null} else {body[key].clone()};}
    value["state"]=if gh {body["state"].clone()} else {json!(if body["state_event"] == "close" {"closed"} else {"active"})};
    value["updated_at"]=json!("2026-10-17T10:00:01Z");
    if let Some(position)=position {values[position]=value.clone();} else {values.push(value.clone());}state.effects += 1;result(value)
}
impl Fixture {
    async fn start(provider:ForgeKind) -> Result<Self> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let ca_key=rcgen::KeyPair::generate()?;let mut ca_params=rcgen::CertificateParams::new(Vec::<String>::new())?;
        // Its own name: Windows takes a leaf whose issuer equals its subject (rcgen's default for both) as self-signed.
        ca_params.distinguished_name.push(rcgen::DnType::CommonName,"Noli test CA");
        ca_params.is_ca=rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);ca_params.key_usages=vec![rcgen::KeyUsagePurpose::KeyCertSign,rcgen::KeyUsagePurpose::CrlSign];
        let ca=ca_params.self_signed(&ca_key)?;let trust=CaTrust::from_pem(ca.pem().as_bytes())?;
        let key=rcgen::KeyPair::generate()?;let cert=rcgen::CertificateParams::new(vec!["127.0.0.1".into()])?.signed_by(&key,&rcgen::Issuer::from_params(&ca_params,&ca_key))?;
        let config=rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![cert.der().clone()],rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into())?;
        let acceptor=TlsAcceptor::from(Arc::new(config));let listener=TcpListener::bind("127.0.0.1:0").await?;let base=format!("https://{}",listener.local_addr()?);
        let origin=ForgeOrigin {artifact_registry_base:None,id:ForgeOriginId(base.clone()),provider,web_base:base.clone(),rest_base:format!("{base}/api/{}",if provider==ForgeKind::Github {"v3"} else {"v4"}),graphql_base:None,ca_policy:Some(trust.policy_ref()),revision:1};
        let mut initial=State::default();initial.labels.insert("projects/17".into(),vec![label(11,"Original",true),label(12,"Unrelated",true)]);initial.labels.insert("projects/18".into(),vec![label(51,"Source",true)]);
        initial.milestones.insert("projects/17".into(),vec![milestone(21,provider==ForgeKind::Github,&base,"projects/17")]);
        initial.labels.insert("groups/5".into(),vec![label(31,"Group",false)]);initial.labels.insert("groups/4".into(),vec![label(41,"Ancestor",false)]);
        initial.milestones.insert("groups/5".into(),vec![milestone(61,false,&base,"groups/5")]);
        initial.iterations=vec![json!({"id":71,"iid":1,"group_id":5,"title":null,"description":null,"state":2,"start_date":"2026-10-17","due_date":"2026-10-24","updated_at":UPDATED,"web_url":format!("{base}/groups/team/-/iterations/1")})];
        let state=Arc::new(Mutex::new(initial));let task_state=state.clone();let stop=CancellationToken::new();let task_stop=stop.clone();
        tokio::spawn(async move {loop {
            let accepted=tokio::select! {_=task_stop.cancelled()=>return,value=listener.accept()=>value};let Ok((socket,_))=accepted else{return;};let acceptor=acceptor.clone();let state=task_state.clone();let base=base.clone();
            tokio::spawn(async move {
                let Ok(mut stream)=acceptor.accept(socket).await else{return;};let mut bytes=Vec::new();let mut buffer=[0u8;4096];
                let end=loop {let n=stream.read(&mut buffer).await.unwrap_or(0);if n==0 || bytes.len()>1024*1024{return;}bytes.extend_from_slice(&buffer[..n]);if let Some(end)=bytes.windows(4).position(|v|v==b"\r\n\r\n"){break end+4;}};
                let header=String::from_utf8_lossy(&bytes[..end]).to_string();let mut first=header.lines().next().unwrap().split_ascii_whitespace();let method=first.next().unwrap();let target=first.next().unwrap();
                let field=|name:&str|header.lines().filter_map(|v|v.split_once(':')).find(|(k,_)|k.eq_ignore_ascii_case(name)).map(|(_,v)|v.trim());
                if field("authorization") != Some(format!("Bearer {TOKEN}").as_str()){let _=stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;return;}
                let len=field("content-length").and_then(|v|v.parse::<usize>().ok()).unwrap_or(0);if len>1024*1024{return;}
                while bytes.len()<end+len {let n=stream.read(&mut buffer).await.unwrap_or(0);if n==0{return;}bytes.extend_from_slice(&buffer[..n]);}
                let body=if len==0 {Value::Null} else {serde_json::from_slice(&bytes[end..end+len]).unwrap()};
                let (status,body,extra)=route(&mut state.lock(),provider==ForgeKind::Github,method,target,&body,&base);
                let body=if status==204 {Vec::new()} else {serde_json::to_vec(&body).unwrap()};let header=format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",body.len());
                let _=stream.write_all(header.as_bytes()).await;let _=stream.write_all(&body).await;let _=stream.shutdown().await;
            });
        }});
        Ok(Self {origin,trust,state,stop})
    }
    fn client(&self)->Result<ForgeClient> {Ok(NativeTransport::new(TransportConfig {mutation_spacing:Duration::ZERO,requests_per_window:10000,..TransportConfig::default()})?.client(self.origin.clone(),Some(self.trust.clone()),ActorContext::Account {id:ForgeAccountId(ACCOUNT.into()),credential:BearerCredential::new(TOKEN)?})?)}
    fn repository(&self,id:&str)->StableRepositoryId {if self.origin.provider==ForgeKind::Github {StableRepositoryId::Github {repository_id:id.into(),node_id:format!("R_{id}")}} else {StableRepositoryId::Gitlab {project_id:id.into()}}}
    fn context(&self)->ForgeCacheContext {ForgeCacheContext {repository:ForgeRepositoryRef {origin:self.origin.id.clone(),id:self.repository("17")},account:ForgeAccountId(ACCOUNT.into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:self.origin.ca_policy.clone()}}
    fn operation(&self,mutation:ForgeMetadataMutation)->Result<ForgeMutationIdentity> {
        let context=self.context();let payload=ForgeMutationPayload::Metadata {mutation};let payload_digest=mutations::payload_digest(&payload)?;
        Ok(ForgeMutationIdentity {operation_id:"019a12a0-0000-7000-8000-000000000256".into(),command_id:"metadata-test".into(),subject:ForgeApprovalSubject::RepositoryHuman {repository:context.repository.clone()},owner:ForgeMutationOwner::Rpc {session_id:"metadata-test".into()},actor:ForgeActingIdentity {origin:self.origin.id.clone(),account:context.account.clone(),user_id:"19".into(),login:"actor".into(),authorization_generation:1,binding_generation:Some(1)},target:ForgeResourceHandle {origin:self.origin.id.clone(),account:context.account.clone(),repository:context.repository.id.clone(),kind:ForgeResourceKind::Repository,resource:if self.origin.provider==ForgeKind::Github {ForgeResourceId::Github {id:"17".into(),node_id:Some("R_17".into()),number:None}} else {ForgeResourceId::Gitlab {id:"17".into(),number:None}},web_url:format!("{}/team/repo",self.origin.web_base)},context,payload,payload_digest,precondition:ForgeMutationPrecondition::Metadata})
    }
}
fn fields(name:&str)->ForgeLabelFields {ForgeLabelFields {name:name.into(),color:"ddeeff".into(),description:"New description".into(),priority:None}}
async fn label_read(f:&Fixture,scope:ForgeMetadataScope,name:&str)->Result<ForgeLabelSnapshot> {let data=metadata::read(&f.client()?,&f.context(),&ForgeMetadataRead::Label {scope,name:name.into(),include_inherited:false},&CancellationToken::new()).await?;let ForgeMetadataData::Label(value)=data else{panic!("label data")};Ok(value)}
async fn milestone_read(f:&Fixture,scope:ForgeMetadataScope,id:&str)->Result<ForgeMilestoneSnapshot> {let data=metadata::read(&f.client()?,&f.context(),&ForgeMetadataRead::Milestone {scope,id:id.into()},&CancellationToken::new()).await?;let ForgeMetadataData::Milestone(value)=data else{panic!("milestone data")};Ok(value)}
async fn apply(f:&Fixture,mutation:ForgeMetadataMutation)->Result<ForgeMetadataEvidence> {
    let mut op=f.operation(mutation.clone())?;let client=f.client()?;let cancel=CancellationToken::new();
    let proposal:ForgeWriteToolProposal=serde_json::from_value(json!({"target":op.target,"payload":{"kind":"metadata","mutation":mutation},"precondition":op.precondition}))?;
    let resolved=noli_forge::write_tools::resolve(&client,&op.context,proposal,&cancel).await?;
    assert_eq!(resolved.target,op.target);assert_eq!(resolved.payload,op.payload);assert_eq!(resolved.precondition,op.precondition);
    op.payload=resolved.payload;op.precondition=resolved.precondition;
    let prepared=mutations::prepare(&client,&op,&cancel).await?;mutations::dispatch(&client,prepared,&cancel).await?;
    let effects=f.state.lock().effects;let restored:ForgeMutationIdentity=serde_json::from_slice(&serde_json::to_vec(&op)?)?;
    let outcome=mutations::reconcile(&f.client()?,&restored,&cancel).await?;
    let mutations::Reconciliation::Acknowledged(ForgeMutationEvidence::Metadata {evidence})=outcome else {panic!("exact metadata reconciliation")};
    assert!(evidence.matches(&mutation));assert_eq!(f.state.lock().effects,effects);Ok(evidence)
}

#[tokio::test]
async fn lifecycle_requests_reconcile_both_providers_without_replay()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let scope=ForgeMetadataScope::Repository;
        apply(&f,ForgeMetadataMutation::CreateLabel {scope:scope.clone(),fields:fields("Created")}).await?;
        let original=label_read(&f,scope.clone(),"Original").await?;
        apply(&f,ForgeMetadataMutation::EditLabel {expected:original,fields:fields("Renamed / label")}).await?;
        let renamed=label_read(&f,scope.clone(),"Renamed / label").await?;
        let delete=ForgeMetadataMutation::DeleteLabel {expected:renamed,confirmed:true};assert!(delete.destructive());apply(&f,delete).await?;
        assert_eq!(label_read(&f,scope.clone(),"Unrelated").await?.id,"12");
        let initial=milestone_read(&f,scope.clone(),if provider==ForgeKind::Github {"7"} else {"21"}).await?;
        let mut fields=initial.fields.clone();fields.description="Changed description".into();fields.due_date=Some("2026-11-01".into());if provider==ForgeKind::Gitlab {fields.start_date=Some("2026-10-17".into());}
        apply(&f,ForgeMetadataMutation::EditMilestone {expected:initial,fields:fields.clone()}).await?;
        for closed in [true,false] {let expected=milestone_read(&f,scope.clone(),if provider==ForgeKind::Github {"7"} else {"21"}).await?;let mut fields=expected.fields.clone();fields.closed=closed;apply(&f,ForgeMetadataMutation::EditMilestone {expected,fields}).await?;}
        let expected=milestone_read(&f,scope.clone(),if provider==ForgeKind::Github {"7"} else {"21"}).await?;
        let delete=ForgeMetadataMutation::DeleteMilestone {expected,confirmed:true};assert!(delete.destructive());apply(&f,delete).await?;
        fields.title="Created milestone".into();fields.closed=false;
        apply(&f,ForgeMetadataMutation::CreateMilestone {scope,fields}).await?;
        assert_eq!(f.state.lock().effects,8);
    }Ok(())
}

#[tokio::test]
async fn clones_bind_foreign_native_source_and_exact_force_destination()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let scope=ForgeMetadataScope::Repository;let cancel=CancellationToken::new();
        let source_read=ForgeMetadataRead::CloneRepository {path:"team/source".into()};
        let source_data=metadata::read(&f.client()?,&f.context(),&source_read,&cancel).await?;
        assert!(metadata::validate_data(&f.context(),&source_read,&source_data).is_ok());
        let ForgeMetadataData::CloneRepository(source)=source_data else {panic!("clone repository")};
        let source_repository=source.repository.id;assert_eq!(source_repository,f.repository("18"));
        let sources=metadata::read(&f.client()?,&f.context(),&ForgeMetadataRead::CloneSources {source_repository:source_repository.clone(),scope:scope.clone(),page:1},&cancel).await?;
        let ForgeMetadataData::Labels(sources)=sources else {panic!("clone sources")};let source=sources.items[0].clone();
        let clone=ForgeMetadataMutation::CloneLabel {source_repository:source_repository.clone(),source:source.clone(),destination:scope.clone(),name:"Copied".into(),expected_destination:None};
        apply(&f,clone.clone()).await?;assert!(metadata::prepare(&f.client()?,&f.operation(clone.clone())?,&clone,&cancel).await.is_err());
        let expected=label_read(&f,scope.clone(),"Original").await?;
        let force=ForgeMetadataMutation::CloneLabel {source_repository:source_repository.clone(),source:source.clone(),destination:scope.clone(),name:"Original".into(),expected_destination:Some(expected)};
        f.state.lock().labels.get_mut("projects/18").unwrap()[0]["description"]=json!("Source changed");
        assert!(matches!(metadata::prepare(&f.client()?,&f.operation(force.clone())?,&force,&cancel).await,Err(ForgeError::Conflict(_))));
        f.state.lock().labels.get_mut("projects/18").unwrap()[0]["description"]=json!("Original label");
        // Make force a real edit, while retaining the exact source observation.
        f.state.lock().labels.get_mut("projects/17").unwrap()[0]["description"]=json!("Destination differs");
        let expected=label_read(&f,scope.clone(),"Original").await?;
        let force=ForgeMetadataMutation::CloneLabel {source_repository,source,destination:scope.clone(),name:"Original".into(),expected_destination:Some(expected)};
        apply(&f,force).await?;assert_eq!(label_read(&f,scope,"Unrelated").await?.id,"12");
        assert_eq!(f.state.lock().effects,2);assert!(f.state.lock().requests.iter().all(|(method,path,_)|method=="GET" || path.starts_with(if provider == ForgeKind::Github {"repos/team/repo/"} else {"projects/17/"})));
    }Ok(())
}

#[tokio::test]
async fn exact_snapshot_preconditions_permissions_and_explicit_deletion()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let expected=label_read(&f,ForgeMetadataScope::Repository,"Original").await?;let cancel=CancellationToken::new();
        let unconfirmed=ForgeMetadataMutation::DeleteLabel {expected:expected.clone(),confirmed:false};assert!(unconfirmed.validate().is_err());
        let mutation=ForgeMetadataMutation::DeleteLabel {expected:expected.clone(),confirmed:true};let op=f.operation(mutation.clone())?;
        f.state.lock().labels.get_mut("projects/17").unwrap()[0]["id"]=json!(99);
        assert!(matches!(metadata::prepare(&f.client()?,&op,&mutation,&cancel).await,Err(ForgeError::Conflict(_))));
        f.state.lock().labels.get_mut("projects/17").unwrap()[0]["id"]=json!(11);f.state.lock().denied=true;
        assert!(matches!(metadata::prepare(&f.client()?,&op,&mutation,&cancel).await,Err(ForgeError::PermissionDenied(_))));
        f.state.lock().denied=false;f.state.lock().unreadable=true;
        assert!(metadata::reconcile(&f.client()?,&op,&mutation,&cancel).await.is_err());
        f.state.lock().unreadable=false;
        let mut forged=op.clone();forged.payload_digest="different".into();assert!(metadata::prepare(&f.client()?,&forged,&mutation,&cancel).await.is_err());
        let mut forged=op.clone();forged.actor.authorization_generation+=1;assert!(metadata::prepare(&f.client()?,&forged,&mutation,&cancel).await.is_err());
        assert_eq!(f.state.lock().effects,0);
    }Ok(())
}

#[tokio::test]
async fn pagination_rebuilds_scope_and_never_treats_failed_scans_as_absence()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;f.state.lock().labels.insert("projects/17".into(),(1..=51).map(|id|label(id,&format!("Label{id}"),true)).collect());
        let read=ForgeMetadataRead::Labels {scope:ForgeMetadataScope::Repository,include_inherited:false,page:1};let cancel=CancellationToken::new();
        let first=metadata::read(&f.client()?,&f.context(),&read,&cancel).await?;let ForgeMetadataData::Labels(first)=first else{panic!("page")};assert_eq!(first.items.len(),50);assert_eq!(first.next_page,Some(2));
        let second=metadata::read(&f.client()?,&f.context(),&ForgeMetadataRead::Labels {scope:ForgeMetadataScope::Repository,include_inherited:false,page:2},&cancel).await?;let ForgeMetadataData::Labels(second)=second else{panic!("page")};assert_eq!(second.items.len(),1);assert_eq!(second.next_page,None);
        let create=ForgeMetadataMutation::CreateLabel {scope:ForgeMetadataScope::Repository,fields:fields("Label51")};assert!(matches!(metadata::prepare(&f.client()?,&f.operation(create.clone())?,&create,&cancel).await,Err(ForgeError::Conflict(_))));
        f.state.lock().bad_continuation=true;assert!(metadata::read(&f.client()?,&f.context(),&read,&cancel).await.is_err());
        let create=ForgeMetadataMutation::CreateLabel {scope:ForgeMetadataScope::Repository,fields:fields("Absent")};assert!(metadata::prepare(&f.client()?,&f.operation(create.clone())?,&create,&cancel).await.is_err());
        assert_eq!(f.state.lock().effects,0);
    }Ok(())
}

#[tokio::test]
async fn gitlab_inherited_group_scopes_and_nullable_iterations_are_native()->Result<()> {
    let f=Fixture::start(ForgeKind::Gitlab).await?;let cancel=CancellationToken::new();let group=ForgeMetadataScope::GitlabGroup {group_id:"5".into()};
    let data=metadata::read(&f.client()?,&f.context(),&ForgeMetadataRead::Labels {scope:ForgeMetadataScope::Repository,include_inherited:true,page:1},&cancel).await?;
    let ForgeMetadataData::Labels(data)=data else{panic!("labels")};assert!(data.items.iter().any(|v|v.scope==group));assert!(data.items.iter().any(|v|v.scope==ForgeMetadataScope::GitlabGroup {group_id:"4".into()}));
    apply(&f,ForgeMetadataMutation::CreateLabel {scope:group.clone(),fields:fields("New group label")}).await?;
    let expected=label_read(&f,group.clone(),"New group label").await?;apply(&f,ForgeMetadataMutation::EditLabel {expected,fields:fields("Renamed group")}).await?;
    let expected=label_read(&f,group.clone(),"Renamed group").await?;apply(&f,ForgeMetadataMutation::DeleteLabel {expected,confirmed:true}).await?;
    let mut expected=milestone_read(&f,group.clone(),"61").await?;let mut desired=expected.fields.clone();desired.closed=true;
    apply(&f,ForgeMetadataMutation::EditMilestone {expected:expected.clone(),fields:desired}).await?;expected=milestone_read(&f,group.clone(),"61").await?;
    apply(&f,ForgeMetadataMutation::DeleteMilestone {expected,confirmed:true}).await?;
    let data=metadata::read(&f.client()?,&f.context(),&ForgeMetadataRead::Iterations {scope:ForgeMetadataScope::Repository,include_inherited:false,state:ForgeIterationState::All,page:1},&cancel).await?;
    let ForgeMetadataData::Iterations(data)=data else{panic!("iterations")};assert_eq!(data.items[0].title,None);assert_eq!(data.items[0].scope,group.clone());
    metadata::read(&f.client()?,&f.context(),&ForgeMetadataRead::Iteration {scope:group.clone(),id:"71".into(),include_inherited:false},&cancel).await?;
    let escape=ForgeMetadataRead::Labels {scope:ForgeMetadataScope::GitlabGroup {group_id:"99".into()},include_inherited:false,page:1};assert!(matches!(metadata::read(&f.client()?,&f.context(),&escape,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    f.state.lock().iterations[0]["group_id"]=json!(99);assert!(metadata::read(&f.client()?,&f.context(),&ForgeMetadataRead::Iteration {scope:ForgeMetadataScope::Repository,id:"71".into(),include_inherited:true},&cancel).await.is_err());
    f.state.lock().wrong_owner=true;assert!(metadata::read(&f.client()?,&f.context(),&ForgeMetadataRead::Milestones {scope:ForgeMetadataScope::Repository,include_inherited:true,state:ForgeMetadataState::All,page:1},&cancel).await.is_err());
    Ok(())
}

#[tokio::test]
async fn stale_milestones_and_forced_clone_destinations_never_dispatch()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f=Fixture::start(provider).await?;let cancel=CancellationToken::new();let scope=ForgeMetadataScope::Repository;
        let expected=milestone_read(&f,scope.clone(),if provider==ForgeKind::Github {"7"} else {"21"}).await?;
        let mut fields=expected.fields.clone();fields.closed=true;
        let mutation=ForgeMetadataMutation::EditMilestone {expected,fields};let op=f.operation(mutation.clone())?;
        f.state.lock().milestones.get_mut("projects/17").unwrap()[0]["updated_at"]=json!("2026-10-17T11:00:00Z");
        assert!(matches!(metadata::prepare(&f.client()?,&op,&mutation,&cancel).await,Err(ForgeError::Conflict(_))));
        let source_repository=f.repository("18");
        let read=ForgeMetadataRead::CloneSource {source_repository:source_repository.clone(),scope:scope.clone(),name:"Source".into()};
        let ForgeMetadataData::Label(source)=metadata::read(&f.client()?,&f.context(),&read,&cancel).await? else {panic!("clone source")};
        let expected=label_read(&f,scope.clone(),"Original").await?;
        let force=ForgeMetadataMutation::CloneLabel {source_repository,source,destination:scope.clone(),name:"Original".into(),expected_destination:Some(expected)};
        f.state.lock().labels.get_mut("projects/17").unwrap()[0]["archived"]=json!(true);
        assert!(matches!(metadata::prepare(&f.client()?,&f.operation(force.clone())?,&force,&cancel).await,Err(ForgeError::Conflict(_))));
        let bad_scope=ForgeMetadataMutation::CreateLabel {scope:ForgeMetadataScope::GitlabGroup {group_id:"99".into()},fields:fields_label()};
        assert!(metadata::prepare(&f.client()?,&f.operation(bad_scope.clone())?,&bad_scope,&cancel).await.is_err());
        assert_eq!(f.state.lock().effects,0);
    }Ok(())
}
fn fields_label()->ForgeLabelFields {fields("Never sent")}

#[tokio::test]
async fn native_colors_priorities_group_milestones_and_cache_validation()->Result<()> {
    let f=Fixture::start(ForgeKind::Gitlab).await?;let scope=ForgeMetadataScope::Repository;let group=ForgeMetadataScope::GitlabGroup {group_id:"5".into()};
    let mut color=fields("CSS color");color.color="RebeccaPurple".into();color.priority=Some(3);
    apply(&f,ForgeMetadataMutation::CreateLabel {scope:scope.clone(),fields:color}).await?;
    let expected=label_read(&f,scope.clone(),"CSS color").await?;assert_eq!(expected.fields.color,"663399");assert_eq!(expected.fields.priority,Some(3));
    let mut fields=expected.fields.clone();fields.priority=None;
    apply(&f,ForgeMetadataMutation::EditLabel {expected,fields}).await?;
    let desired=ForgeMilestoneFields {title:"Group created".into(),description:"Group description".into(),due_date:Some("2026-12-01".into()),start_date:Some("2026-11-01".into()),closed:false};
    let evidence=apply(&f,ForgeMetadataMutation::CreateMilestone {scope:group.clone(),fields:desired}).await?;
    let ForgeMetadataEvidence::Milestone {snapshot:expected}=evidence else {panic!("milestone evidence")};
    let mut fields=expected.fields.clone();fields.closed=true;
    let evidence=apply(&f,ForgeMetadataMutation::EditMilestone {expected,fields}).await?;
    let ForgeMetadataEvidence::Milestone {snapshot:expected}=evidence else {panic!("milestone evidence")};
    let mut fields=expected.fields.clone();fields.closed=false;fields.due_date=None;fields.start_date=None;
    apply(&f,ForgeMetadataMutation::EditMilestone {expected,fields}).await?;
    let read=ForgeMetadataRead::Labels {scope:scope.clone(),include_inherited:false,page:1};
    let mut data=metadata::read(&f.client()?,&f.context(),&read,&CancellationToken::new()).await?;
    assert!(metadata::validate_data(&f.context(),&read,&data).is_ok());
    if let ForgeMetadataData::Labels(page)=&mut data {page.items[0].scope=group;}
    assert!(metadata::validate_data(&f.context(),&read,&data).is_err());
    let github=Fixture::start(ForgeKind::Github).await?;let mut fields=fields_label();fields.color="red".into();
    let invalid=ForgeMetadataMutation::CreateLabel {scope,fields};
    assert!(metadata::prepare(&github.client()?,&github.operation(invalid.clone())?,&invalid,&CancellationToken::new()).await.is_err());
    Ok(())
}

#[tokio::test]
async fn github_due_timestamps_compare_instants_and_native_normalization()->Result<()> {
    let f=Fixture::start(ForgeKind::Github).await?;
    let fields=ForgeMilestoneFields {title:"Offset due date".into(),description:String::new(),due_date:Some("2026-11-01T01:00:00.000+01:00".into()),start_date:None,closed:false};
    let mutation=ForgeMetadataMutation::CreateMilestone {scope:ForgeMetadataScope::Repository,fields};
    let evidence=apply(&f,mutation.clone()).await?;assert!(evidence.matches(&mutation));
    let ForgeMetadataEvidence::Milestone {mut snapshot}=evidence else{panic!("milestone")};
    assert_eq!(snapshot.fields.due_date.as_deref(),Some("2026-11-01T00:00:00Z"));
    snapshot.fields.due_date=Some("2026-11-01T00:00:01Z".into());
    assert!(!ForgeMetadataEvidence::Milestone {snapshot}.matches(&mutation));
    Ok(())
}

#[test]
fn metadata_validation_rejects_invalid_dates_and_unbound_deletion() {
    let fields=ForgeMilestoneFields {title:"Date validation".into(),description:String::new(),due_date:Some("2026-02-30".into()),start_date:None,closed:false};
    assert!(ForgeMetadataMutation::CreateMilestone {scope:ForgeMetadataScope::Repository,fields:fields.clone()}.validate().is_err());
    let mut timestamp=fields;timestamp.due_date=Some("2026-11-01T12:61:00Z".into());
    assert!(ForgeMetadataMutation::CreateMilestone {scope:ForgeMetadataScope::Repository,fields:timestamp}.validate().is_err());
    let expected=ForgeLabelSnapshot {scope:ForgeMetadataScope::Repository,id:"01".into(),fields:fields_label(),archived:None};
    assert!(ForgeMetadataMutation::DeleteLabel {expected:expected.clone(),confirmed:true}.validate().is_err());
    let mut expected=expected;expected.id="1".into();
    assert!(ForgeMetadataMutation::DeleteLabel {expected,confirmed:false}.validate().is_err());
    assert_eq!(forge_metadata_color("LightGoldenRodYellow"),Some("fafad2"));
}

#[tokio::test]
async fn milestone_preconditions_compare_revision_instants_without_ignoring_other_fields() -> Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        let original = milestone_read(&fixture,ForgeMetadataScope::Repository,if provider == ForgeKind::Github {"7"} else {"21"}).await?;
        let mut fields = original.fields.clone(); fields.description = "Approved change".into();
        for timestamp in ["2026-10-17T11:00:00+01:00","2026-10-17T10:00:00.000000000Z"] {
            let mut expected = original.clone(); expected.updated_at = timestamp.into();
            let mutation = ForgeMetadataMutation::EditMilestone {expected,fields:fields.clone()};
            let identity = fixture.operation(mutation.clone())?;
            assert!(metadata::prepare(&client,&identity,&mutation,&cancel).await.is_ok(),"{provider:?}: {timestamp}");
        }
        for timestamp in ["2026-10-17T10:00:00.000000001Z","2026-10-17T10:00:01Z","malformed"] {
            let mut expected = original.clone(); expected.updated_at = timestamp.into();
            let mutation = ForgeMetadataMutation::EditMilestone {expected,fields:fields.clone()};
            assert!(matches!(metadata::prepare(&client,&fixture.operation(mutation.clone())?,&mutation,&cancel).await,Err(ForgeError::Conflict(_))));
        }
        let mut changed = original.clone(); changed.fields.description = "Unapproved baseline".into();
        let mutation = ForgeMetadataMutation::EditMilestone {expected:changed,fields:fields.clone()};
        assert!(matches!(metadata::prepare(&client,&fixture.operation(mutation.clone())?,&mutation,&cancel).await,Err(ForgeError::Conflict(_))));
        fixture.state.lock().milestones.get_mut("projects/17").unwrap()[0]["updated_at"] = json!("malformed");
        let mut expected = original; expected.updated_at = "malformed".into();
        let mutation = ForgeMetadataMutation::EditMilestone {expected,fields};
        assert!(matches!(metadata::prepare(&client,&fixture.operation(mutation.clone())?,&mutation,&cancel).await,Err(ForgeError::Conflict(_))));
        assert_eq!(fixture.state.lock().effects,0);
    }
    Ok(())
}
