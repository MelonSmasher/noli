//! Native TLS requests through the public agent schema, resolver and mutation dispatcher.
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use noli_forge::{mutations, projects, ForgeError, transport::{ActorContext, BearerCredential, CaTrust, ForgeClient, NativeTransport, TransportConfig}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_util::sync::CancellationToken;
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const TOKEN: &str = "disposable-project-lifecycle-token";
const UPDATED: &str = "2026-10-17T10:00:00Z";
fn page(nodes: Value) -> Value {json!({"nodes":nodes,"pageInfo":{"hasNextPage":false,"endCursor":null}})}
fn org() -> Value {json!({"id":"O_1","login":"team","__typename":"Organization","node_id":"O_1"})}
fn native_project(id: &str, title: &str) -> Value {json!({"id":id,"number":if id == "PVT_1" {1} else {2},"title":title,"shortDescription":"","readme":"","public":false,"closed":false,"template":false,"updatedAt":UPDATED,"viewerCanUpdate":true,"owner":org(),"repositories":page(json!([{"id":"R_17"} ])),"teams":page(json!([]))})}
fn native_board() -> Value {json!({"id":9,"name":"Delivery","project":{"id":17},"labels":[],"milestone":null,"assignee":null,"iteration":null,"weight":null,"hide_backlog_list":false,"hide_closed_list":false})}
struct State {projects:BTreeMap<String,Value>,fields:BTreeMap<String,Vec<Value>>,items:BTreeMap<String,Vec<Value>>,boards:Vec<Value>,lists:Vec<Value>,writes:usize,writable:bool,member:bool}
impl Default for State {fn default() -> Self {Self {projects:BTreeMap::from([("PVT_1".into(),native_project("PVT_1","Roadmap"))]),fields:BTreeMap::from([("PVT_1".into(),vec![json!({"__typename":"ProjectV2Field","id":"F_title","name":"Title","dataType":"TITLE"})])]),items:BTreeMap::new(),boards:vec![native_board()],lists:vec![],writes:0,writable:true,member:true}}}
fn route(state: &mut State, github: bool, method: &str, path: &str, body: &Value, base: &str) -> (u16,Value) {
    if path.ends_with("/repositories/17") || path.ends_with("/projects/17") {return (200,if github {json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":format!("{base}/team/repo")})} else {json!({"id":17,"path_with_namespace":"team/repo","web_url":format!("{base}/team/repo"),"archived":false,"permissions":{"project_access":{"access_level":if state.writable {40} else {10}}}})});}
    if path.ends_with("/user") {return (200,json!({"id":19,"login":"actor"}));}
    if path.contains("/memberships/") {return (200,json!({"state":if state.member {"active"} else {"pending"},"role":"member"}));}
    if path.ends_with("/teams/7") {return (200,json!({"id":7,"node_id":"T_7","slug":"developers","organization":org()}));}
    if path.ends_with("/graphql") {
        let query = body["query"].as_str().unwrap_or(""); let vars = &body["variables"]; let id = vars["id"].as_str().unwrap_or("");
        if query.starts_with("mutation ") {
            if !state.writable {return (403,json!({"message":"Denied"}));}
            let i = &vars["input"]; let pid = i["projectId"].as_str().unwrap_or("PVT_1");
            if query.contains("createProjectV2(") || query.contains("copyProjectV2(") {
                if i["ownerId"] != "O_1" {return (400,json!({}));}
                let mut project = native_project("PVT_new",i["title"].as_str().unwrap_or("")); project["repositories"] = page(json!([]));
                state.projects.insert("PVT_new".into(),project);
                if query.contains("copyProjectV2(") {let fields = state.fields.get(pid).cloned().unwrap_or_default(); state.fields.insert("PVT_new".into(),fields); if i["includeDraftIssues"] == true {let mut items = state.items.get(pid).cloned().unwrap_or_default(); items.retain(|v| v["content"]["__typename"] == "DraftIssue"); for item in &mut items {item["project"]["id"] = json!("PVT_new");} state.items.insert("PVT_new".into(),items);}}
            } else if query.contains("updateProjectV2(") {let Some(p) = state.projects.get_mut(pid) else {return (404,json!({}));}; for key in ["title","shortDescription","readme","public","closed"] {p[key] = i[key].clone();}}
            else if query.contains("unmarkProjectV2AsTemplate(") {state.projects.get_mut(pid).unwrap()["template"] = json!(false);}
            else if query.contains("markProjectV2AsTemplate(") {state.projects.get_mut(pid).unwrap()["template"] = json!(true);}
            else if query.contains("deleteProjectV2(") {state.projects.remove(pid);}
            else if query.contains("createProjectV2Field(") {
                let field = if i["dataType"] == "SINGLE_SELECT" {json!({"__typename":"ProjectV2SingleSelectField","id":"F_custom","name":i["name"],"options":i["singleSelectOptions"].as_array().unwrap().iter().enumerate().map(|(n,v)| json!({"id":format!("opt_{n}"),"name":v["name"]})).collect::<Vec<_>>()})} else {json!({"__typename":"ProjectV2Field","id":"F_custom","name":i["name"],"dataType":i["dataType"]})}; state.fields.entry(pid.into()).or_default().push(field);
            } else if query.contains("deleteProjectV2Field(") {for fields in state.fields.values_mut() {fields.retain(|v| v["id"] != i["fieldId"]);}}
            else if query.contains("addProjectV2DraftIssue(") {state.items.entry(pid.into()).or_default().push(json!({"id":"PVTI_new","updatedAt":UPDATED,"isArchived":false,"project":{"id":pid},"content":{"__typename":"DraftIssue","id":"DI_new","title":i["title"],"body":i["body"]}}));}
            else if query.contains("addProjectV2ItemById(") {if i["contentId"] != "I_91" {return (400,json!({}));} state.items.entry(pid.into()).or_default().push(json!({"id":"PVTI_task","updatedAt":UPDATED,"isArchived":false,"project":{"id":pid},"content":{"__typename":"Issue","id":"I_91","title":"Task","repository":{"id":"R_17"}}}));}
            else if query.contains("updateProjectV2DraftIssue(") {for items in state.items.values_mut() {for item in items {if item["content"]["id"] == i["draftIssueId"] {item["content"]["title"] = i["title"].clone(); item["content"]["body"] = i["body"].clone();}}}}
            else if query.contains("updateProjectV2ItemFieldValue(") || query.contains("clearProjectV2ItemFieldValue(") {
                let clear = query.contains("clearProjectV2ItemFieldValue("); assert_eq!(i.as_object().unwrap().len(),if clear {3} else {4});
                let Some(item) = state.items.entry(pid.into()).or_default().iter_mut().find(|item| item["id"] == i["itemId"]) else {return (404,json!({}));};
                if item.get("fieldValues").is_none() {item["fieldValues"] = page(json!([]));}
                let values = item["fieldValues"]["nodes"].as_array_mut().unwrap(); values.retain(|value| value["field"]["id"] != i["fieldId"]);
                if !clear {
                    let (input_key,output_key,kind) = [ ("text","text","ProjectV2ItemFieldTextValue"),("number","number","ProjectV2ItemFieldNumberValue"),("date","date","ProjectV2ItemFieldDateValue"),("singleSelectOptionId","optionId","ProjectV2ItemFieldSingleSelectValue"),("iterationId","iterationId","ProjectV2ItemFieldIterationValue") ].into_iter().find(|(key,_,_)| i["value"].get(*key).is_some()).unwrap();
                    assert_eq!(i["value"].as_object().unwrap().len(),1); let mut value = json!({"__typename":kind,"field":{"id":i["fieldId"]}}); value[output_key] = i["value"][input_key].clone(); values.push(value);
                }
                item["updatedAt"] = json!("2026-10-17T11:00:00Z");
            }
            else if query.contains("deleteProjectV2Item(") {state.items.entry(pid.into()).or_default().retain(|v| v["id"] != i["itemId"]);}
            else if query.contains("archiveProjectV2Item(") || query.contains("unarchiveProjectV2Item(") {let archived = !query.contains("unarchiveProjectV2Item("); for item in state.items.entry(pid.into()).or_default() {if item["id"] == i["itemId"] {item["isArchived"] = json!(archived);}}}
            else if query.contains("linkProjectV2ToRepository(") || query.contains("unlinkProjectV2FromRepository(") {if i["repositoryId"] != "R_17" {return (400,json!({}));} let linked = !query.contains("unlinkProjectV2FromRepository("); state.projects.get_mut(pid).unwrap()["repositories"] = page(if linked {json!([{"id":"R_17"}])} else {json!([])});}
            else if query.contains("linkProjectV2ToTeam(") || query.contains("unlinkProjectV2FromTeam(") {if i["teamId"] != "T_7" {return (400,json!({}));} let linked = !query.contains("unlinkProjectV2FromTeam("); state.projects.get_mut(pid).unwrap()["teams"] = page(if linked {json!([{"id":"T_7"}])} else {json!([])});}
            else {return (400,json!({"message":"Unknown mutation"}));}
            state.writes += 1; return (200,json!({"data":{"accepted":{"id":"native"}}}));
        }
        if query.contains("NoliProjectOwners(") {return (200,json!({"data":{"viewer":{"id":"U_19","login":"actor","databaseId":19,"__typename":"User"},"node":{"id":"R_17","owner":org()}}}));}
        if query.contains("NoliOwnerProjects(") {return (200,json!({"data":{"node":{"projectsV2":page(json!(state.projects.values().cloned().collect::<Vec<_>>()))}}}));}
        if query.contains("NoliProjectCollection(") {let items = state.items.get(id).cloned().unwrap_or_default().into_iter().map(|mut item| {if item.get("fieldValues").is_none() {item["fieldValues"] = page(json!([]));} item}).collect::<Vec<_>>(); let fields = state.fields.get(id).cloned().unwrap_or_default().into_iter().map(|mut field| {if field.get("updatedAt").is_none() {field["updatedAt"] = json!(UPDATED);} field}).collect::<Vec<_>>(); return (200,json!({"data":{"node":{"id":id,"fields":page(json!(fields)),"items":page(json!(items))}}}));}
        if query.contains("NoliProjectRepositoryPermission(") {return (200,json!({"data":{"node":{"id":"R_17","viewerPermission":"ADMIN","isArchived":false}}}));}
        if query.contains("NoliProjectOwnerPermission(") {return (200,json!({"data":{"node":{"id":"O_1","viewerCanCreateProjects":state.writable && state.member}}}));}
        if query.contains("NoliProjectContent(") {return (200,json!({"data":{"node":{"id":"I_91","__typename":"Issue","repository":{"id":"R_17"}}}}));}
        if query.contains("NoliProjectTeams(") {return (200,json!({"data":{"node":{"id":"O_1","teams":page(json!([{"id":"T_7","databaseId":7,"slug":"developers","organization":org()}]))}}}));}
        let value = state.projects.get(id).cloned().map(|mut p| {p["viewerCanUpdate"] = json!(state.writable); p}).unwrap_or(Value::Null); return (200,json!({"data":{"node":value}}));
    }
    if path.ends_with("/boards/9/lists") {
        if method == "GET" {return (200,json!(state.lists));}
        if method == "POST" && state.writable {let (kind,id) = ["label","assignee","milestone","iteration"].into_iter().find_map(|key| body[format!("{key}_id")].as_str().map(|id| (key,id.parse::<u64>().unwrap()))).unwrap(); let mut v = json!({"id":5,"position":0,"max_issue_count":0,"max_issue_weight":0,"limit_metric":null}); v[kind] = if kind == "label" {json!({"name":"Ready"})} else {json!({"id":id,"name":"Ready"})}; state.lists.push(v); state.writes += 1; return (201,state.lists[0].clone());}
    }
    if path.ends_with("/boards/9/lists/5") && state.writable {
        if method == "PUT" {assert_eq!(body.as_object().unwrap().len(),1); state.lists[0]["position"] = body["position"].clone(); state.writes += 1; return (200,state.lists[0].clone());}
        if method == "DELETE" {state.lists.clear(); state.writes += 1; return (204,Value::Null);}
    }
    if path.ends_with("/boards") {
        if method == "GET" {return (200,json!(state.boards));}
        if method == "POST" && state.writable {assert_eq!(body.as_object().unwrap().len(),1); let mut board = native_board(); board["id"] = json!(10); board["name"] = body["name"].clone(); state.boards.push(board.clone()); state.writes += 1; return (201,board);}
    }
    if path.ends_with("/boards/9") || path.ends_with("/boards/10") {
        let id = if path.ends_with("/10") {10} else {9};
        if method == "GET" {return state.boards.iter().find(|v| v["id"] == id).cloned().map(|v| (200,v)).unwrap_or((404,json!({})));}
        if !state.writable {return (403,json!({}));}
        if method == "DELETE" {state.boards.retain(|v| v["id"] != id); state.writes += 1; return (204,Value::Null);}
        if method == "PUT" {let board = state.boards.iter_mut().find(|v| v["id"] == id).unwrap(); for key in ["name","hide_backlog_list","hide_closed_list"] {if let Some(value) = body.get(key) {board[key] = value.clone();}} state.writes += 1; return (200,board.clone());}
    }
    if path.ends_with("/projects/17/labels") {return (200,json!([{"id":11,"name":"Ready"}]));}
    (404,json!({"message":"Unknown fixture endpoint"}))
}
struct Fixture {origin:ForgeOrigin,trust:CaTrust,state:Arc<Mutex<State>>,stop:CancellationToken}
impl Drop for Fixture {fn drop(&mut self) {self.stop.cancel();}}
impl Fixture {
    async fn start(provider: ForgeKind) -> Result<Self> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let ca_key = rcgen::KeyPair::generate()?; let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new())?;
        // Its own name: Windows takes a leaf whose issuer equals its subject (rcgen's default for both) as self-signed.
        ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Noli test CA");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained); ca_params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign,rcgen::KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key)?; let trust = CaTrust::from_pem(ca.pem().as_bytes())?;
        let key = rcgen::KeyPair::generate()?; let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])?.signed_by(&key,&rcgen::Issuer::from_params(&ca_params,&ca_key))?;
        let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![cert.der().clone()],rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into())?;
        let acceptor = TlsAcceptor::from(Arc::new(config)); let listener = TcpListener::bind("127.0.0.1:0").await?; let base = format!("https://{}",listener.local_addr()?);
        let origin = ForgeOrigin {artifact_registry_base:None,id:ForgeOriginId(base.clone()),provider,web_base:base.clone(),rest_base:format!("{base}/api/{}",if provider == ForgeKind::Github {"v3"} else {"v4"}),graphql_base:Some(format!("{base}/api/graphql")),ca_policy:Some(trust.policy_ref()),revision:1};
        let state = Arc::new(Mutex::new(State::default())); let stop = CancellationToken::new(); let task_stop = stop.clone(); let task_state = state.clone();
        tokio::spawn(async move {loop {
            let socket = tokio::select! {_ = task_stop.cancelled()=>return,result = listener.accept()=>match result {Ok((s,_))=>s,Err(_)=>return}};
            let acceptor = acceptor.clone(); let state = task_state.clone(); let base = base.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(socket).await else {return;}; let mut bytes = Vec::new(); let mut buffer = [0u8;4096];
                let end = loop {let n = stream.read(&mut buffer).await.unwrap_or(0); if n == 0 || bytes.len() > 1024*1024 {return;} bytes.extend_from_slice(&buffer[..n]); if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {break end+4;}};
                let header = String::from_utf8_lossy(&bytes[..end]).to_string(); let mut first = header.lines().next().unwrap_or("").split_ascii_whitespace(); let method = first.next().unwrap_or(""); let path = first.next().unwrap_or("").split('?').next().unwrap_or("");
                let get = |name:&str| header.lines().filter_map(|v| v.split_once(':')).find(|(k,_)| k.eq_ignore_ascii_case(name)).map(|(_,v)| v.trim());
                if get("authorization") != Some(format!("Bearer {TOKEN}").as_str()) {return;}
                let length = get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0); if length > 1024*1024 {return;}
                while bytes.len() < end+length {let n = stream.read(&mut buffer).await.unwrap_or(0); if n == 0 {return;} bytes.extend_from_slice(&buffer[..n]);}
                let body = if length == 0 {Value::Null} else {serde_json::from_slice(&bytes[end..end+length]).unwrap_or(Value::Null)};
                let (status,value) = route(&mut state.lock(),provider == ForgeKind::Github,method,path,&body,&base);
                let bytes = if status == 204 {Vec::new()} else {serde_json::to_vec(&value).unwrap()}; let response = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len());
                let _ = stream.write_all(response.as_bytes()).await; let _ = stream.write_all(&bytes).await; let _ = stream.shutdown().await;
            });
        }});
        Ok(Self {origin,trust,state,stop})
    }
    fn client(&self) -> Result<ForgeClient> {Ok(NativeTransport::new(TransportConfig {mutation_spacing:Duration::ZERO,requests_per_window:10000,..TransportConfig::default()})?.client(self.origin.clone(),Some(self.trust.clone()),ActorContext::Account {id:self.context().account,credential:BearerCredential::new(TOKEN)?})?)}
    fn context(&self) -> ForgeCacheContext {ForgeCacheContext {repository:ForgeRepositoryRef {origin:self.origin.id.clone(),id:if self.origin.provider == ForgeKind::Github {StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}} else {StableRepositoryId::Gitlab {project_id:"17".into()}}},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000176".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:self.origin.ca_policy.clone()}}
    fn identity(&self, operation: ForgeProjectMutation) -> Result<ForgeMutationIdentity> {
        let context = self.context(); let payload = ForgeMutationPayload::Projects {operation}; let payload_digest = mutations::payload_digest(&payload)?; let github = self.origin.provider == ForgeKind::Github;
        Ok(ForgeMutationIdentity {operation_id:"019a12a0-0000-7000-8000-000000000177".into(),command_id:"project-command".into(),subject:ForgeApprovalSubject::RepositoryHuman {repository:context.repository.clone()},owner:ForgeMutationOwner::Rpc {session_id:"project-test".into()},actor:ForgeActingIdentity {origin:self.origin.id.clone(),account:context.account.clone(),user_id:"19".into(),login:"actor".into(),authorization_generation:1,binding_generation:Some(1)},target:ForgeResourceHandle {origin:self.origin.id.clone(),account:context.account.clone(),repository:context.repository.id.clone(),kind:ForgeResourceKind::Repository,resource:if github {ForgeResourceId::Github {id:"17".into(),node_id:Some("R_17".into()),number:None}} else {ForgeResourceId::Gitlab {id:"17".into(),number:None}},web_url:format!("{}/team/repo",self.origin.web_base)},context,payload,payload_digest,precondition:ForgeMutationPrecondition::Projects})
    }
}
async fn pipeline(client: &ForgeClient, fixture: &Fixture, operation: ForgeProjectMutation) -> Result<ForgeMutationEvidence> {
    let mut identity = fixture.identity(operation.clone())?; let cancel = CancellationToken::new();
    let proposal: ForgeWriteToolProposal = serde_json::from_value(json!({"target":identity.target,"payload":{"kind":"projects","operation":operation},"precondition":{"kind":"projects"}}))?;
    assert_eq!(proposal.class(),if operation.is_destructive() {ForgeWriteClass::Delete} else {ForgeWriteClass::Fields});
    let resolved = noli_forge::write_tools::resolve(client,&identity.context,proposal,&cancel).await?; identity.payload = resolved.payload; identity.precondition = resolved.precondition;
    let prepared = mutations::prepare(client,&identity,&cancel).await?; client.request(prepared.into_request(),&cancel).await?;
    let mutations::Reconciliation::Acknowledged(evidence) = mutations::reconcile(client,&identity,&cancel).await? else {panic!("native mutation must reconcile");};
    Ok(evidence)
}
async fn project_snapshot(client: &ForgeClient, fixture: &Fixture, id: &str) -> Result<ForgeProjectSnapshot> {let ForgeProjectData::Project(v) = projects::read(client,&fixture.context(),&ForgeProjectRead::Project {project_id:id.into()},&CancellationToken::new()).await? else {panic!("project");}; Ok(v)}
async fn item_snapshot(client: &ForgeClient, fixture: &Fixture, id: &str) -> Result<ForgeProjectItemSnapshot> {let ForgeProjectData::Items(v) = projects::read(client,&fixture.context(),&ForgeProjectRead::Items {project_id:"PVT_1".into(),after:None},&CancellationToken::new()).await? else {panic!("items");}; Ok(v.items.into_iter().find(|v| v.id == id).unwrap())}
#[tokio::test]
async fn github_project_fields_drafts_links_and_lifecycle_use_public_pipeline() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; let client = fixture.client()?;
    let expected = project_snapshot(&client,&fixture,"PVT_1").await?; let mut settings = expected.settings.clone(); settings.title = "Edited".into(); settings.closed = true; settings.public = true; settings.description = "Description".into(); settings.readme = "Readme".into();
    pipeline(&client,&fixture,ForgeProjectMutation::Edit {expected,settings}).await?;
    let expected = project_snapshot(&client,&fixture,"PVT_1").await?;
    pipeline(&client,&fixture,ForgeProjectMutation::Template {expected,template:true}).await?;
    for kind in [ForgeProjectNewFieldKind::Text,ForgeProjectNewFieldKind::Number,ForgeProjectNewFieldKind::Date,ForgeProjectNewFieldKind::SingleSelect {options:vec!["Ready".into(),"Done".into()]}] {
        let project = project_snapshot(&client,&fixture,"PVT_1").await?;
        pipeline(&client,&fixture,ForgeProjectMutation::FieldCreate {project,name:"Custom".into(),kind}).await?;
        let ForgeProjectData::Fields(fields) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Fields {project_id:"PVT_1".into(),after:None},&CancellationToken::new()).await? else {panic!("fields");};
        assert!(fields.items.iter().any(|v| matches!(v,ForgeProjectLifecycleField::Native {data_type,..} if data_type == "TITLE")));
        let expected = fields.items.iter().find(|field| field.custom().is_some()).unwrap().clone();
        pipeline(&client,&fixture,ForgeProjectMutation::FieldDelete {project:project_snapshot(&client,&fixture,"PVT_1").await?,expected}).await?;
    }
    pipeline(&client,&fixture,ForgeProjectMutation::ItemAdd {project:project_snapshot(&client,&fixture,"PVT_1").await?,content_id:"I_91".into()}).await?;
    pipeline(&client,&fixture,ForgeProjectMutation::ItemCreate {project:project_snapshot(&client,&fixture,"PVT_1").await?,title:"Draft".into(),body:"Body".into()}).await?;
    pipeline(&client,&fixture,ForgeProjectMutation::ItemEdit {project:project_snapshot(&client,&fixture,"PVT_1").await?,expected:item_snapshot(&client,&fixture,"PVTI_new").await?,title:"Updated draft".into(),body:"Updated body".into()}).await?;
    for archived in [true,false] {pipeline(&client,&fixture,ForgeProjectMutation::ItemArchive {project:project_snapshot(&client,&fixture,"PVT_1").await?,expected:item_snapshot(&client,&fixture,"PVTI_new").await?,archived}).await?;}
    let owner = project_snapshot(&client,&fixture,"PVT_1").await?.owner;
    let team = ForgeProjectTeam {id:"T_7".into(),database_id:"7".into(),organization:owner.clone(),slug:"developers".into()};
    for linked in [true,false] {pipeline(&client,&fixture,ForgeProjectMutation::TeamLink {expected:project_snapshot(&client,&fixture,"PVT_1").await?,team:team.clone(),linked}).await?;}
    for linked in [false,true] {pipeline(&client,&fixture,ForgeProjectMutation::RepositoryLink {expected:project_snapshot(&client,&fixture,"PVT_1").await?,repository_id:"R_17".into(),linked}).await?;}
    let source = project_snapshot(&client,&fixture,"PVT_1").await?;
    let ForgeProjectData::Fields(fields) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Fields {project_id:source.id.clone(),after:None},&CancellationToken::new()).await? else {panic!("fields");};
    let ForgeProjectData::Items(items) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Items {project_id:source.id.clone(),after:None},&CancellationToken::new()).await? else {panic!("items");};
    pipeline(&client,&fixture,ForgeProjectMutation::Copy {source,source_fields:fields.items,source_items:items.items,owner:owner.clone(),title:"Copy".into(),include_drafts:true}).await?;
    pipeline(&client,&fixture,ForgeProjectMutation::Delete {expected:project_snapshot(&client,&fixture,"PVT_new").await?}).await?;
    pipeline(&client,&fixture,ForgeProjectMutation::Create {owner,title:"Created".into()}).await?;
    pipeline(&client,&fixture,ForgeProjectMutation::Delete {expected:project_snapshot(&client,&fixture,"PVT_new").await?}).await?;
    for id in ["PVTI_new","PVTI_task"] {pipeline(&client,&fixture,ForgeProjectMutation::ItemDelete {project:project_snapshot(&client,&fixture,"PVT_1").await?,expected:item_snapshot(&client,&fixture,id).await?}).await?;}
    assert_eq!(fixture.state.lock().writes,25);
    Ok(())
}
#[tokio::test]
async fn gitlab_board_and_all_list_kinds_use_public_pipeline() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Gitlab).await?; let client = fixture.client()?; let cancel = CancellationToken::new();
    let ForgeProjectData::Board(mut board) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Board {board_id:"9".into()},&cancel).await? else {panic!("board");};
    let mut settings = board.settings.clone(); settings.name = "Edited board".into(); settings.hide_closed_list = true;
    pipeline(&client,&fixture,ForgeProjectMutation::BoardEdit {expected:board,settings}).await?;
    let ForgeProjectData::Board(current) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Board {board_id:"9".into()},&cancel).await? else {panic!("board");}; board = current;
    for kind in [ForgeIssueBoardListKind::Label("11".into()),ForgeIssueBoardListKind::Assignee("19".into()),ForgeIssueBoardListKind::Milestone("21".into()),ForgeIssueBoardListKind::Iteration("31".into())] {
        pipeline(&client,&fixture,ForgeProjectMutation::ListCreate {board:board.clone(),kind}).await?;
        let ForgeProjectData::Lists(lists) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Lists {board_id:"9".into(),page:1},&cancel).await? else {panic!("lists");};
        let expected = lists.items[0].clone(); let mut settings = expected.settings.clone(); settings.position = 2;
        pipeline(&client,&fixture,ForgeProjectMutation::ListEdit {board:board.clone(),expected,settings}).await?;
        let ForgeProjectData::Lists(lists) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Lists {board_id:"9".into(),page:1},&cancel).await? else {panic!("lists");};
        pipeline(&client,&fixture,ForgeProjectMutation::ListDelete {board:board.clone(),expected:lists.items[0].clone()}).await?;
    }
    let mut settings = board.settings.clone(); settings.name = "Created board".into(); settings.hide_closed_list = false;
    pipeline(&client,&fixture,ForgeProjectMutation::BoardCreate {settings}).await?;
    let ForgeProjectData::Board(created) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Board {board_id:"10".into()},&cancel).await? else {panic!("board");};
    pipeline(&client,&fixture,ForgeProjectMutation::BoardDelete {expected:created}).await?;
    assert_eq!(fixture.state.lock().writes,15); Ok(())
}
#[tokio::test]
async fn stale_snapshots_permission_membership_and_changed_authority_have_zero_writes() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; let client = fixture.client()?; let cancel = CancellationToken::new();
    let expected = project_snapshot(&client,&fixture,"PVT_1").await?; let mut settings = expected.settings.clone(); settings.title = "Changed".into();
    let identity = fixture.identity(ForgeProjectMutation::Edit {expected:expected.clone(),settings})?;
    fixture.state.lock().projects.get_mut("PVT_1").unwrap()["updatedAt"] = json!("2026-10-17T10:01:00Z");
    assert!(matches!(mutations::prepare(&client,&identity,&cancel).await,Err(ForgeError::Conflict(_))));
    fixture.state.lock().projects.get_mut("PVT_1").unwrap()["updatedAt"] = json!(UPDATED);
    fixture.state.lock().writable = false;
    assert!(mutations::prepare(&client,&identity,&cancel).await.is_err());
    fixture.state.lock().writable = true; fixture.state.lock().member = false;
    let identity = fixture.identity(ForgeProjectMutation::TeamLink {expected,team:ForgeProjectTeam {id:"T_7".into(),database_id:"7".into(),organization:ForgeProjectOwner {id:"O_1".into(),login:"team".into(),kind:ForgeProjectOwnerKind::Organization},slug:"developers".into()},linked:true})?;
    assert!(matches!(mutations::prepare(&client,&identity,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    let mut changed = identity; changed.actor.authorization_generation += 1;
    assert!(mutations::prepare(&client,&changed,&cancel).await.is_err());
    assert_eq!(fixture.state.lock().writes,0); Ok(())
}

#[tokio::test]
async fn copy_binds_custom_and_native_field_values_even_without_project_revision_changes() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; let client = fixture.client()?; let cancel = CancellationToken::new();
    {
        let mut state = fixture.state.lock();
        state.fields.get_mut("PVT_1").unwrap().extend([json!({"__typename":"ProjectV2Field","id":"F_text","name":"Notes","dataType":"TEXT"}),json!({"__typename":"ProjectV2Field","id":"F_users","name":"Assignees","dataType":"ASSIGNEES"})]);
        state.items.insert("PVT_1".into(),vec![json!({"id":"PVTI_source","updatedAt":UPDATED,"isArchived":false,"project":{"id":"PVT_1"},"content":{"__typename":"DraftIssue","id":"DI_source","title":"Draft","body":"Body"},"fieldValues":page(json!([{"__typename":"ProjectV2ItemFieldTextValue","field":{"id":"F_text"},"text":"Original"},{"__typename":"ProjectV2ItemFieldUserValue","field":{"id":"F_users"},"users":page(json!([{"id":"U_19","login":"actor"}]))}]))})]);
    }
    let source = project_snapshot(&client,&fixture,"PVT_1").await?;
    let ForgeProjectData::Fields(fields) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Fields {project_id:source.id.clone(),after:None},&cancel).await? else {panic!("fields");};
    let ForgeProjectData::Items(items) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Items {project_id:source.id.clone(),after:None},&cancel).await? else {panic!("items");};
    assert_eq!(items.items[0].fields[0].value,ForgeProjectValue::Text("Original".into())); assert_eq!(items.items[0].native_fields[0].nodes[0].id,"U_19");
    let operation = ForgeProjectMutation::Copy {owner:source.owner.clone(),source,source_fields:fields.items,source_items:items.items,title:"Copy".into(),include_drafts:true};
    let identity = fixture.identity(operation.clone())?;
    fixture.state.lock().items.get_mut("PVT_1").unwrap()[0]["fieldValues"]["nodes"][0]["text"] = json!("Concurrent edit");
    assert!(matches!(mutations::prepare(&client,&identity,&cancel).await,Err(ForgeError::Conflict(_)))); assert_eq!(fixture.state.lock().writes,0);
    fixture.state.lock().items.get_mut("PVT_1").unwrap()[0]["fieldValues"]["nodes"][0]["text"] = json!("Original");
    pipeline(&client,&fixture,operation).await?; assert_eq!(fixture.state.lock().writes,1); Ok(())
}

#[tokio::test]
async fn gitlab_permission_and_stale_board_changes_block_the_public_dispatcher() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Gitlab).await?; let client = fixture.client()?; let cancel = CancellationToken::new();
    let ForgeProjectData::Board(expected) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Board {board_id:"9".into()},&cancel).await? else {panic!("board");};
    let identity = fixture.identity(ForgeProjectMutation::BoardDelete {expected})?;
    fixture.state.lock().writable = false; assert!(matches!(mutations::prepare(&client,&identity,&cancel).await,Err(ForgeError::PermissionDenied(_))));
    fixture.state.lock().writable = true; fixture.state.lock().boards[0]["name"] = json!("Concurrent name");
    assert!(matches!(mutations::prepare(&client,&identity,&cancel).await,Err(ForgeError::Conflict(_)))); assert_eq!(fixture.state.lock().writes,0); Ok(())
}

#[tokio::test]
async fn native_field_revision_changes_invalidate_deletion_without_writing() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; let client = fixture.client()?; let cancel = CancellationToken::new();
    let ForgeProjectData::Fields(fields) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Fields {project_id:"PVT_1".into(),after:None},&cancel).await? else {panic!("fields");};
    let expected = fields.items.into_iter().next().unwrap(); let field_id = expected.id().to_owned();
    let op = ForgeProjectMutation::FieldDelete {project:project_snapshot(&client,&fixture,"PVT_1").await?,expected}; let identity = fixture.identity(op)?;
    fixture.state.lock().fields.get_mut("PVT_1").unwrap().iter_mut().find(|field| field["id"].as_str() == Some(field_id.as_str())).unwrap()["updatedAt"] = json!("2026-10-17T11:00:00Z");
    assert!(matches!(mutations::prepare(&client,&identity,&cancel).await,Err(ForgeError::Conflict(_)))); assert_eq!(fixture.state.lock().writes,0); Ok(())
}

fn seed_item_field_fixtures(fixture: &Fixture) {
    let mut state = fixture.state.lock();
    state.fields.get_mut("PVT_1").unwrap().extend([
        json!({"__typename":"ProjectV2Field","id":"F_text","name":"Notes","dataType":"TEXT"}),
        json!({"__typename":"ProjectV2Field","id":"F_number","name":"Estimate","dataType":"NUMBER"}),
        json!({"__typename":"ProjectV2Field","id":"F_date","name":"Due","dataType":"DATE"}),
        json!({"__typename":"ProjectV2SingleSelectField","id":"F_state","name":"Status","options":[{"id":"ready","name":"Ready"}]}),
        json!({"__typename":"ProjectV2IterationField","id":"F_sprint","name":"Sprint","configuration":{"iterations":[{"id":"sprint","title":"Sprint"}],"completedIterations":[]}}),
        json!({"__typename":"ProjectV2Field","id":"F_other","name":"Stable","dataType":"TEXT"}),
        json!({"__typename":"ProjectV2Field","id":"F_users","name":"Assignees","dataType":"ASSIGNEES"}),
    ]);
    let values = page(json!([{"__typename":"ProjectV2ItemFieldTextValue","field":{"id":"F_other"},"text":"Stable"},{"__typename":"ProjectV2ItemFieldUserValue","field":{"id":"F_users"},"users":page(json!([{"id":"U_19","login":"actor"}]))}]));
    state.items.insert("PVT_1".into(),vec![
        json!({"id":"PVTI_draft","updatedAt":UPDATED,"isArchived":false,"project":{"id":"PVT_1"},"content":{"__typename":"DraftIssue","id":"DI_draft","title":"Draft","body":"Body"},"fieldValues":values}),
        json!({"id":"PVTI_foreign","updatedAt":UPDATED,"isArchived":false,"project":{"id":"PVT_1"},"content":{"__typename":"Issue","id":"I_foreign","title":"Foreign task","repository":{"id":"R_other"}},"fieldValues":values}),
    ]);
}

#[tokio::test]
async fn draft_and_foreign_project_items_set_and_clear_every_custom_field_kind() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; let client = fixture.client()?; let cancel = CancellationToken::new(); seed_item_field_fixtures(&fixture);
    let ForgeProjectData::Fields(fields) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Fields {project_id:"PVT_1".into(),after:None},&cancel).await? else {panic!("fields");};
    for id in ["PVTI_draft","PVTI_foreign"] {
        for (field_id,value) in [("F_text",ForgeProjectValue::Text("Changed".into())),("F_number",ForgeProjectValue::Number("1e3".into())),("F_date",ForgeProjectValue::Date("2028-02-29".into())),("F_state",ForgeProjectValue::SingleSelect("ready".into())),("F_sprint",ForgeProjectValue::Iteration("sprint".into()))] {
            let field = fields.items.iter().find(|field| field.id() == field_id).unwrap().clone();
            pipeline(&client,&fixture,ForgeProjectMutation::ItemField {project:project_snapshot(&client,&fixture,"PVT_1").await?,expected:item_snapshot(&client,&fixture,id).await?,field:field.clone(),value:Some(value)}).await?;
            let changed = item_snapshot(&client,&fixture,id).await?; assert!(changed.fields.iter().any(|value| value.field_id == field_id));
            pipeline(&client,&fixture,ForgeProjectMutation::ItemField {project:project_snapshot(&client,&fixture,"PVT_1").await?,expected:changed,field,value:None}).await?;
            let cleared = item_snapshot(&client,&fixture,id).await?; assert_eq!(cleared.fields.len(),1); assert_eq!(cleared.fields[0].field_id,"F_other"); assert_eq!(cleared.native_fields[0].nodes[0].id,"U_19");
        }
    }
    assert_eq!(fixture.state.lock().writes,20); Ok(())
}

#[tokio::test]
async fn item_field_preflight_rejects_changed_options_revision_and_unrelated_item_values() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; let client = fixture.client()?; let cancel = CancellationToken::new(); seed_item_field_fixtures(&fixture);
    let ForgeProjectData::Fields(fields) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Fields {project_id:"PVT_1".into(),after:None},&cancel).await? else {panic!("fields");};
    let field = fields.items.into_iter().find(|field| field.id() == "F_state").unwrap();
    let identity = fixture.identity(ForgeProjectMutation::ItemField {project:project_snapshot(&client,&fixture,"PVT_1").await?,expected:item_snapshot(&client,&fixture,"PVTI_foreign").await?,field,value:Some(ForgeProjectValue::SingleSelect("ready".into()))})?;
    {
        let mut state = fixture.state.lock(); let field = state.fields.get_mut("PVT_1").unwrap().iter_mut().find(|field| field["id"] == "F_state").unwrap(); field["options"][0]["id"] = json!("other");
    }
    assert!(matches!(mutations::prepare(&client,&identity,&cancel).await,Err(ForgeError::Conflict(_))));
    {
        let mut state = fixture.state.lock(); let field = state.fields.get_mut("PVT_1").unwrap().iter_mut().find(|field| field["id"] == "F_state").unwrap(); field["options"][0]["id"] = json!("ready"); field["updatedAt"] = json!("2026-10-17T11:00:00Z");
    }
    assert!(matches!(mutations::prepare(&client,&identity,&cancel).await,Err(ForgeError::Conflict(_))));
    {
        let mut state = fixture.state.lock(); state.fields.get_mut("PVT_1").unwrap().iter_mut().find(|field| field["id"] == "F_state").unwrap()["updatedAt"] = json!(UPDATED);
        state.items.get_mut("PVT_1").unwrap().iter_mut().find(|item| item["id"] == "PVTI_foreign").unwrap()["fieldValues"]["nodes"][0]["text"] = json!("Concurrent unrelated change");
    }
    assert!(matches!(mutations::prepare(&client,&identity,&cancel).await,Err(ForgeError::Conflict(_)))); assert_eq!(fixture.state.lock().writes,0); Ok(())
}

#[tokio::test]
async fn project_field_item_and_copy_preconditions_compare_revision_instants() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?;
    let client = fixture.client()?;
    let cancel = CancellationToken::new();
    seed_item_field_fixtures(&fixture);
    let project = project_snapshot(&client,&fixture,"PVT_1").await?;
    let item = item_snapshot(&client,&fixture,"PVTI_draft").await?;
    let ForgeProjectData::Fields(fields) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Fields {project_id:"PVT_1".into(),after:None},&cancel).await? else {panic!("fields");};
    let field = fields.items.iter().find(|v| v.id() == "F_text").unwrap().clone();
    for target in 0..3 {
        for (timestamp,accepted) in [
            ("2026-10-17T11:00:00+01:00",true),("2026-10-17T10:00:00.000000000Z",true),
            ("2026-10-17T10:00:00.000000001Z",false),("2026-10-17T10:00:01Z",false),("malformed",false),
        ] {
            let mut project = project.clone(); let mut expected = item.clone(); let mut field = field.clone();
            match target {
                0 => project.updated_at = timestamp.into(),
                1 => {let ForgeProjectLifecycleField::Custom {updated_at,..} = &mut field else {panic!("custom field");}; *updated_at = timestamp.into();},
                _ => expected.updated_at = timestamp.into(),
            }
            let identity = fixture.identity(ForgeProjectMutation::ItemField {project,expected,field,value:Some(ForgeProjectValue::Text("Changed".into()))})?;
            let result = mutations::prepare(&client,&identity,&cancel).await;
            if accepted {assert!(result.is_ok(),"target {target}, {timestamp}");}
            else if timestamp == "malformed" {assert!(result.is_err(),"malformed expected revisions must fail closed before dispatch");}
            else {assert!(matches!(result,Err(ForgeError::Conflict(_))),"target {target}, {timestamp}");}
        }
    }
    let ForgeProjectData::Items(items) = projects::read(&client,&fixture.context(),&ForgeProjectRead::Items {project_id:"PVT_1".into(),after:None},&cancel).await? else {panic!("items");};
    let mut source = project.clone(); source.updated_at = "2026-10-17T11:00:00+01:00".into();
    let mut source_fields = fields.items;
    for field in &mut source_fields {match field {ForgeProjectLifecycleField::Custom {updated_at,..} | ForgeProjectLifecycleField::Native {updated_at,..} => *updated_at = "2026-10-17T10:00:00.000000000Z".into()}}
    let mut source_items = items.items;
    for item in &mut source_items {item.updated_at = "2026-10-17T11:00:00+01:00".into();}
    let identity = fixture.identity(ForgeProjectMutation::Copy {owner:source.owner.clone(),source,source_fields,source_items,title:"Revision copy".into(),include_drafts:true})?;
    assert!(mutations::prepare(&client,&identity,&cancel).await.is_ok());
    for target in 0..3 {
        let mut project = project.clone(); let mut expected = item.clone(); let mut field = field.clone();
        {
            let mut state = fixture.state.lock();
            match target {
                0 => {state.projects.get_mut("PVT_1").unwrap()["updatedAt"] = json!("malformed"); project.updated_at = "malformed".into();},
                1 => {state.fields.get_mut("PVT_1").unwrap().iter_mut().find(|v| v["id"] == "F_text").unwrap()["updatedAt"] = json!("malformed"); let ForgeProjectLifecycleField::Custom {updated_at,..} = &mut field else {panic!("custom");}; *updated_at = "malformed".into();},
                _ => {state.items.get_mut("PVT_1").unwrap().iter_mut().find(|v| v["id"] == "PVTI_draft").unwrap()["updatedAt"] = json!("malformed"); expected.updated_at = "malformed".into();},
            }
        }
        let identity = fixture.identity(ForgeProjectMutation::ItemField {project,expected,field,value:Some(ForgeProjectValue::Text("Changed".into()))})?;
        // Malformed expected/provider revisions can fail validation before comparison.
        assert!(mutations::prepare(&client,&identity,&cancel).await.is_err());
        let mut state = fixture.state.lock();
        state.projects.get_mut("PVT_1").unwrap()["updatedAt"] = json!(UPDATED);
        state.fields.get_mut("PVT_1").unwrap().iter_mut().find(|v| v["id"] == "F_text").unwrap()["updatedAt"] = json!(UPDATED);
        state.items.get_mut("PVT_1").unwrap().iter_mut().find(|v| v["id"] == "PVTI_draft").unwrap()["updatedAt"] = json!(UPDATED);
    }
    assert_eq!(fixture.state.lock().writes,0);
    Ok(())
}
