//! Stateful TLS provider qualification. These tests do not replace Runtime/journal/UI smoke.
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use noli_forge::{boards, mutations, ForgeError, transport::{ActorContext, BearerCredential, CaTrust, ForgeClient, NativeTransport, TransportConfig}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_util::sync::CancellationToken;
type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
const TOKEN: &str = "disposable-board-provider-token";
const UPDATED: &str = "2026-10-12T10:00:00Z";

struct State {
    fields: BTreeMap<String, Value>, labels: Vec<String>, assignees: Vec<u64>, milestone: u64, iteration: u64,
    effects: usize, accessible: bool, writable: bool, premium: bool, updated: String,
}
impl Default for State {
    fn default() -> Self { Self { fields:BTreeMap::from([("text".into(),json!({"text":"Untouched"})),("number".into(),json!({"number":7})),("date".into(),json!({"date":"2026-10-12"})),("select".into(),json!({"singleSelectOptionId":"ready"})),("iteration".into(),json!({"iterationId":"sprint1"}))]),labels:vec!["Ready".into(),"Unrelated".into()],assignees:vec![11,99],milestone:21,iteration:31,effects:0,accessible:true,writable:true,premium:true,updated:UPDATED.into() } }
}
struct Fixture { origin: ForgeOrigin, trust: CaTrust, state: Arc<Mutex<State>>, stop: CancellationToken }
impl Drop for Fixture { fn drop(&mut self) { self.stop.cancel(); } }
fn field_definition(id: &str) -> Value {
    match id {
        "select" => json!({"__typename":"ProjectV2SingleSelectField","id":id,"name":"Status","options":[{"id":"ready","name":"Ready"},{"id":"done","name":"Done"}]}),
        "iteration" => json!({"__typename":"ProjectV2IterationField","id":id,"name":"Iteration","configuration":{"iterations":[{"id":"sprint1","title":"Sprint one"},{"id":"sprint2","title":"Sprint two"}],"completedIterations":[]}}),
        other => json!({"__typename":"ProjectV2Field","id":id,"name":id,"dataType":other.to_uppercase()}),
    }
}
fn page(nodes: Value) -> Value { json!({"nodes":nodes,"pageInfo":{"hasNextPage":false,"endCursor":null}}) }
fn item(state: &State, base: &str) -> Value {
    let values = state.fields.iter().map(|(id,value)| {
        let (kind,key,source) = match id.as_str() {"text"=>("Text","text","text"),"number"=>("Number","number","number"),"date"=>("Date","date","date"),"select"=>("SingleSelect","optionId","singleSelectOptionId"),_=>("Iteration","iterationId","iterationId")};
        let mut field = json!({"__typename":format!("ProjectV2ItemField{kind}Value"),"field":{"id":id}}); field[key] = value[source].clone(); field
    }).collect::<Vec<_>>();
    json!({"id":"PVTI_1","updatedAt":state.updated,"project":{"id":"PVT_1"},"fieldValues":page(json!(values)),"content":{"__typename":"Issue","id":"I_91","databaseId":91,"number":7,"title":"<img src=x onerror=alert(1)>","url":format!("{base}/team/repo/issues/7"),"repository":{"databaseId":17}}})
}
fn lists(premium: bool) -> Vec<Value> {
    let mut lists = vec![json!({"id":1,"label":{"name":"Ready"}}),json!({"id":2,"label":{"name":"Done"}})];
    if premium { lists.extend([json!({"id":3,"assignee":{"id":11,"username":"first"}}),json!({"id":4,"assignee":{"id":12,"username":"second"}}),json!({"id":5,"milestone":{"id":21,"title":"First"}}),json!({"id":6,"milestone":{"id":22,"title":"Second"}}),json!({"id":7,"iteration":{"id":31,"title":"First sprint"}}),json!({"id":8,"iteration":{"id":32,"title":"Second sprint"}})]); }
    lists
}
fn issue(state: &State) -> Value { json!({"id":91,"iid":7,"project_id":17,"title":"Native issue","description":"Keep body","labels":state.labels,"assignees":state.assignees.iter().map(|id| json!({"id":id,"username":format!("user{id}")})).collect::<Vec<_>>(),"milestone":{"id":state.milestone,"title":"Milestone"},"iteration":{"id":state.iteration},"updated_at":state.updated,"state":"opened"}) }
fn route(state: &mut State, github: bool, method: &str, path: &str, body: &Value, base: &str) -> (u16, Value) {
    if path.ends_with("/repositories/17") || path.ends_with("/projects/17") {
        return (200,if github {json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":format!("{base}/team/repo")})} else {json!({"id":17,"path_with_namespace":"team/repo","web_url":format!("{base}/team/repo"),"archived":false,"permissions":{"project_access":{"access_level":if state.writable {30} else {10}}}})});
    }
    if path.ends_with("/graphql") {
        let query = body["query"].as_str().unwrap_or(""); let vars = &body["variables"];
        if github {
            if !state.accessible { return (200,json!({"data":{"node":null},"errors":[{"type":"FORBIDDEN","message":"Denied"}]})); }
            if query.starts_with("mutation ") {
                if !state.writable { return (403,json!({"message":"Denied"})); }
                let input = &vars["input"];
                if input["projectId"] != "PVT_1" || input["itemId"] != "PVTI_1" || input.as_object().is_none_or(|v| v.len() != if query.contains("clearProject") {3} else {4}) { return (400,json!({"message":"Invalid exact field mutation"})); }
                let Some(field) = input["fieldId"].as_str() else { return (400,json!({})); };
                if query.contains("clearProject") { state.fields.remove(field); }
                else {
                    if input["value"].as_object().is_none_or(|v| v.len() != 1) { return (400,json!({})); }
                    state.fields.insert(field.into(),input["value"].clone());
                }
                state.effects += 1;
                return (200,json!({"data":{"updateProjectV2ItemFieldValue":{"projectV2Item":{"id":"PVTI_1"}}}}));
            }
            if query.contains("NoliBoards(") { return (200,json!({"data":{"node":{"id":"R_17","projectsV2":page(json!([{"id":"PVT_1","title":"Native project"}]))}}})); }
            if query.contains("NoliBoardItems(") { return (200,json!({"data":{"node":{"items":page(json!([item(state,base)]))}}})); }
            if query.contains("NoliBoardItem(") { return (200,json!({"data":{"node":item(state,base)}})); }
            return (200,json!({"data":{"node":{"id":"PVT_1","title":"Native project","viewerCanUpdate":state.writable,"repositories":page(json!([{"databaseId":17}])),"fields":page(json!([field_definition("text"),field_definition("number"),field_definition("date"),field_definition("select"),field_definition("iteration")]))}}}));
        }
        if !state.writable { return (403,json!({"message":"Denied"})); }
        if !query.contains("issueMoveList") || vars["project"] != "team/repo" || vars["iid"] != "7" || vars["board"] != "gid://gitlab/Board/9" { return (400,json!({})); }
        let from = vars["source"].as_str().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let to = vars["target"].as_str().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        if !state.premium && (from > 2 || to > 2) { return (403,json!({})); }
        // Independent provider state applies native same-kind vs cross-kind semantics.
        let kind = |id| match id {1|2=>0,3|4=>1,5|6=>2,7|8=>3,_=>99};
        if kind(from) == 99 || kind(to) == 99 { return (400,json!({})); }
        match to {
            1|2 => { let label = if to == 1 {"Ready"} else {"Done"}; if kind(from) == 0 { let old = if from == 1 {"Ready"} else {"Done"}; state.labels.retain(|v| v != old); } if !state.labels.iter().any(|v| v == label) { state.labels.push(label.into()); } },
            3|4 => { let id = if to == 3 {11} else {12}; if kind(from) == 1 { let old = if from == 3 {11} else {12}; state.assignees.retain(|v| *v != old); } if !state.assignees.contains(&id) { state.assignees.push(id); } },
            5|6 => state.milestone = if to == 5 {21} else {22},
            7|8 => state.iteration = if to == 7 {31} else {32},
            _ => unreachable!(),
        }
        state.effects += 1;
        return (200,json!({"data":{"issueMoveList":{"issue":{"id":"gid://gitlab/Issue/91"},"errors":[]}}}));
    }
    if !state.accessible { return (404,json!({"message":"Missing"})); }
    if method != "GET" { return (405,json!({})); }
    if path.ends_with("/boards/9/lists") { return (200,json!(lists(state.premium))); }
    if path.ends_with("/boards/9") { return (200,json!({"id":9,"name":"Native board","project":{"id":17},"labels":[],"milestone":null,"assignee":null,"iteration":null,"weight":null})); }
    if path.ends_with("/boards") { return (200,json!([{"id":9,"name":"Native board","project":{"id":17}}])); }
    if path.ends_with("/issues/7") { return (200,issue(state)); }
    if path.ends_with("/issues") { return (200,json!([issue(state)])); }
    (404,json!({}))
}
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
        let origin = ForgeOrigin { artifact_registry_base: None, id:ForgeOriginId(base.clone()),provider,web_base:base.clone(),rest_base:format!("{base}/api/{}",if provider == ForgeKind::Github {"v3"} else {"v4"}),graphql_base:Some(format!("{base}/api/graphql")),ca_policy:Some(trust.policy_ref()),revision:1 };
        let state = Arc::new(Mutex::new(State::default())); let stop = CancellationToken::new(); let task_stop = stop.clone(); let task_state = state.clone();
        tokio::spawn(async move { loop {
            let accepted = tokio::select! { _ = task_stop.cancelled() => return, value = listener.accept() => value }; let Ok((socket,_)) = accepted else { return; };
            let acceptor = acceptor.clone(); let state = task_state.clone(); let base = base.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(socket).await else { return; }; let mut bytes = Vec::new(); let mut buffer = [0u8;4096];
                let end = loop { let n = stream.read(&mut buffer).await.unwrap_or(0); if n == 0 || bytes.len() > 1024*1024 { return; } bytes.extend_from_slice(&buffer[..n]); if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") { break end+4; } };
                let header = String::from_utf8_lossy(&bytes[..end]).to_string(); let mut first = header.lines().next().unwrap_or("").split_ascii_whitespace(); let method = first.next().unwrap_or(""); let path = first.next().unwrap_or("").split('?').next().unwrap_or("");
                let get = |name: &str| header.lines().filter_map(|v| v.split_once(':')).find(|(key,_)| key.eq_ignore_ascii_case(name)).map(|(_,v)| v.trim());
                if get("authorization") != Some(format!("Bearer {TOKEN}").as_str()) { let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await; return; }
                let length = get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0); if length > 1024*1024 { return; }
                while bytes.len() < end+length { let n = stream.read(&mut buffer).await.unwrap_or(0); if n == 0 { return; } bytes.extend_from_slice(&buffer[..n]); }
                let body = if length == 0 {Value::Null} else {serde_json::from_slice(&bytes[end..end+length]).unwrap_or(Value::Null)};
                let (status,value) = route(&mut state.lock(),provider == ForgeKind::Github,method,path,&body,&base);
                let body = serde_json::to_vec(&value).unwrap(); let response = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
                let _ = stream.write_all(response.as_bytes()).await; let _ = stream.write_all(&body).await; let _ = stream.shutdown().await;
            });
        }});
        Ok(Self {origin,trust,state,stop})
    }
    fn client(&self) -> Result<ForgeClient> {
        Ok(NativeTransport::new(TransportConfig {mutation_spacing:Duration::ZERO,requests_per_window:10000,..TransportConfig::default()})?.client(self.origin.clone(),Some(self.trust.clone()),ActorContext::Account {id:ForgeAccountId("019a12a0-0000-7000-8000-000000000176".into()),credential:BearerCredential::new(TOKEN)?})?)
    }
    fn context(&self) -> ForgeCacheContext {
        ForgeCacheContext {repository:ForgeRepositoryRef {origin:self.origin.id.clone(),id:if self.origin.provider == ForgeKind::Github {StableRepositoryId::Github {repository_id:"17".into(),node_id:"R_17".into()}} else {StableRepositoryId::Gitlab {project_id:"17".into()}}},account:ForgeAccountId("019a12a0-0000-7000-8000-000000000176".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:self.origin.ca_policy.clone()}
    }
    fn operation(&self, mutation: ForgeBoardMutation) -> Result<ForgeMutationIdentity> {
        let context = self.context(); let github = self.origin.provider == ForgeKind::Github;
        let payload = ForgeMutationPayload::Board {mutation}; let digest = mutations::payload_digest(&payload)?;
        Ok(ForgeMutationIdentity {operation_id:"019a12a0-0000-7000-8000-000000000177".into(),command_id:"board-command".into(),subject:ForgeApprovalSubject::RepositoryHuman {repository:context.repository.clone()},owner:ForgeMutationOwner::Rpc {session_id:"board-test".into()},actor:ForgeActingIdentity {origin:self.origin.id.clone(),account:context.account.clone(),user_id:"19".into(),login:"actor".into(),authorization_generation:1,binding_generation:Some(1)},target:ForgeResourceHandle {origin:self.origin.id.clone(),account:context.account.clone(),repository:context.repository.id.clone(),kind:if github {ForgeResourceKind::ProjectItem} else {ForgeResourceKind::Issue},resource:if github {ForgeResourceId::GithubNode {node_id:"PVTI_1".into()}} else {ForgeResourceId::Gitlab {id:"91".into(),number:Some("7".into())}},web_url:format!("{}/team/repo/{}issues/7",self.origin.web_base,if github {""} else {"-/"})},context,payload,payload_digest:digest,precondition:ForgeMutationPrecondition::UpdatedAt {value:UPDATED.into()}})
    }
}

async fn through_agent_schema(client: &ForgeClient, op: &ForgeMutationIdentity, mutation: ForgeBoardMutation, cancel: &CancellationToken) -> Result<mutations::PreparedMutation> {
    let encoded = json!({"target":op.target,"payload":{"kind":"board","mutation":mutation},"precondition":op.precondition});
    let proposal: ForgeWriteToolProposal = serde_json::from_value(encoded)?;
    assert_eq!(proposal.class(), ForgeWriteClass::Fields);
    let resolved = noli_forge::write_tools::resolve(client, &op.context, proposal, cancel).await?;
    assert_eq!(resolved.target, op.target);
    assert_eq!(resolved.payload, op.payload);
    let mut dispatched = op.clone();
    dispatched.payload = resolved.payload;
    dispatched.precondition = resolved.precondition;
    Ok(mutations::prepare(client, &dispatched, cancel).await?)
}

#[tokio::test]
async fn board_timestamp_preconditions_compare_instants_for_both_providers() -> Result<()> {
    let equivalent = ["2026-10-17T11:25:30.590Z", "2026-10-17T11:25:30.590+00:00", "2026-10-17T07:25:30.590-04:00"];
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
        let fixture = Fixture::start(provider).await?;
        let client = fixture.client()?;
        let cancel = CancellationToken::new();
        let board = if provider == ForgeKind::Github { ForgeBoardId::Github { project_id: "PVT_1".into() } } else { ForgeBoardId::Gitlab { board_id: "9".into() } };
        let mutation = match boards::definition(&client, &fixture.context(), &board, &cancel).await? {
            ForgeBoardDefinition::Github { fields, .. } => ForgeBoardMutation::ProjectField { project_id: "PVT_1".into(), field: fields.into_iter().find(|field| field.id == "text").unwrap(), expected: Some(ForgeProjectValue::Text("Untouched".into())), value: Some(ForgeProjectValue::Text("Changed".into())) },
            ForgeBoardDefinition::Gitlab { lists, .. } => ForgeBoardMutation::Move { board_id: "9".into(), source: lists.iter().find(|list| list.id == "1").unwrap().clone(), target: lists.iter().find(|list| list.id == "2").unwrap().clone() },
        };
        for observed in equivalent {
            fixture.state.lock().updated = observed.into();
            for expected in equivalent.into_iter().chain(["2026-10-17T11:25:30.590000001Z", "invalid"]) {
                let mut op = fixture.operation(mutation.clone())?;
                op.precondition = ForgeMutationPrecondition::UpdatedAt { value: expected.into() };
                let result = boards::prepare(&client, &op, &mutation, &cancel).await;
                if equivalent.contains(&expected) { result?; }
                else { assert!(matches!(result, Err(ForgeError::Conflict(_)))); }
            }
        }
        assert_eq!(fixture.state.lock().effects, 0);
    }
    Ok(())
}

#[tokio::test]
async fn github_all_field_types_roundtrip_without_replacing_unrelated_fields() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; let client = fixture.client()?; let cancel = CancellationToken::new();
    let ForgeBoardDefinition::Github {fields,..} = boards::definition(&client,&fixture.context(),&ForgeBoardId::Github {project_id:"PVT_1".into()},&cancel).await? else { panic!("project definition"); };
    for (id,expected,value) in [("text",ForgeProjectValue::Text("Untouched".into()),ForgeProjectValue::Text("Changed".into())),("number",ForgeProjectValue::Number("7".into()),ForgeProjectValue::Number("8.25".into())),("date",ForgeProjectValue::Date("2026-10-12".into()),ForgeProjectValue::Date("2026-10-13".into())),("select",ForgeProjectValue::SingleSelect("ready".into()),ForgeProjectValue::SingleSelect("done".into())),("iteration",ForgeProjectValue::Iteration("sprint1".into()),ForgeProjectValue::Iteration("sprint2".into()))] {
        let field = fields.iter().find(|field| field.id == id).unwrap().clone();
        let mutation = ForgeBoardMutation::ProjectField {project_id:"PVT_1".into(),field,expected:Some(expected),value:Some(value)};
        let op = fixture.operation(mutation.clone())?; let before = fixture.state.lock().fields.clone();
        let request = through_agent_schema(&client,&op,mutation.clone(),&cancel).await?;
        client.request(request.into_request(),&cancel).await?;
        assert!(boards::reconcile(&client,&op,&mutation,&cancel).await?.is_some());
        let state = fixture.state.lock(); for (key,value) in &before { if key != id { assert_eq!(state.fields.get(key),Some(value),"unrelated field {key}"); } }
    }
    assert_eq!(fixture.state.lock().effects,5);
    Ok(())
}

#[tokio::test]
async fn gitlab_native_label_assignee_milestone_iteration_moves_preserve_unrelated_scopes() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Gitlab).await?; let client = fixture.client()?; let cancel = CancellationToken::new();
    let ForgeBoardDefinition::Gitlab {lists,..} = boards::definition(&client,&fixture.context(),&ForgeBoardId::Gitlab {board_id:"9".into()},&cancel).await? else { panic!("board definition"); };
    for (source,target) in [("1","2"),("3","4"),("5","6"),("7","8")] {
        let mutation = ForgeBoardMutation::Move {board_id:"9".into(),source:lists.iter().find(|v| v.id == source).unwrap().clone(),target:lists.iter().find(|v| v.id == target).unwrap().clone()};
        let op = fixture.operation(mutation.clone())?;
        let request = through_agent_schema(&client,&op,mutation.clone(),&cancel).await?;
        // This external label arrives after preparation, before the native write.
        fixture.state.lock().labels.push(format!("Concurrent {source}"));
        client.request(request.into_request(),&cancel).await?;
        assert!(boards::reconcile(&client,&op,&mutation,&cancel).await?.is_some());
        let state = fixture.state.lock(); assert!(state.labels.iter().any(|v| v == "Unrelated")); assert!(state.labels.iter().any(|v| v == &format!("Concurrent {source}"))); assert!(state.assignees.contains(&99));
    }
    let state = fixture.state.lock(); assert_eq!(state.effects,4); assert_eq!(state.milestone,22); assert_eq!(state.iteration,32); assert!(state.labels.contains(&"Done".into()));
    Ok(())
}

#[tokio::test]
async fn denied_access_tier_removal_stale_item_and_final_send_denial_have_zero_effects() -> Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture = Fixture::start(provider).await?; let client = fixture.client()?; let cancel = CancellationToken::new();
        let board = if provider == ForgeKind::Github {ForgeBoardId::Github {project_id:"PVT_1".into()}} else {ForgeBoardId::Gitlab {board_id:"9".into()}};
        fixture.state.lock().accessible = false;
        assert!(matches!(boards::definition(&client,&fixture.context(),&board,&cancel).await,Err(ForgeError::PermissionDenied(_))));
        fixture.state.lock().accessible = true;
        let definition = boards::definition(&client,&fixture.context(),&board,&cancel).await?;
        let mutation = match definition {
            ForgeBoardDefinition::Github {fields,..} => ForgeBoardMutation::ProjectField {project_id:"PVT_1".into(),field:fields.into_iter().find(|v| v.id == "text").unwrap(),expected:Some(ForgeProjectValue::Text("Untouched".into())),value:Some(ForgeProjectValue::Text("Changed".into()))},
            ForgeBoardDefinition::Gitlab {lists,..} => ForgeBoardMutation::Move {board_id:"9".into(),source:lists[0].clone(),target:lists[1].clone()},
        };
        let op = fixture.operation(mutation.clone())?;
        fixture.state.lock().writable = false;
        assert!(matches!(boards::prepare(&client,&op,&mutation,&cancel).await,Err(ForgeError::PermissionDenied(_))));
        fixture.state.lock().writable = true; fixture.state.lock().updated = "2026-10-12T10:00:01Z".into();
        assert!(matches!(boards::prepare(&client,&op,&mutation,&cancel).await,Err(ForgeError::Conflict(_))));
        fixture.state.lock().updated = UPDATED.into();
        let request = boards::prepare(&client,&op,&mutation,&cancel).await?;
        assert!(client.request_with_before_send(request,&cancel,|| async { Err(ForgeError::PermissionDenied("Approval denied at final admission".into())) }).await.is_err());
        if provider == ForgeKind::Gitlab {
            fixture.state.lock().premium = false;
            let ForgeBoardDefinition::Gitlab {lists,..} = boards::definition(&client,&fixture.context(),&board,&cancel).await? else { panic!("board"); };
            assert_eq!(lists.len(),2); assert!(lists.iter().all(|v| matches!(v.scope,ForgeBoardListScope::Label {..})));
        }
        assert_eq!(fixture.state.lock().effects,0);
    }
    Ok(())
}
