//! Private variable handover/provider fixtures; no real accounts or external services.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::{collections::HashMap, sync::Arc, time::Duration};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use noli_forge::{ForgeError, origins, variables, transport::{ActorContext, ApiBody, ApiRequest, ApiResponse, BearerCredential, ForgeClient, ForgeRequester, NativeTransport, TransportConfig}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{TcpListener, TcpStream}};
use tokio_util::sync::CancellationToken;

const PRIVATE: &str = "selected-private-value-DO-NOT-EXPOSE";
#[derive(Clone)]
struct Reply { status: u16, body: Value, next: Option<u32> }
struct Seen { method: String, path: String, query: Vec<(String, String)>, body: Vec<u8> }
struct Fixture {
    origin: ForgeOrigin,
    context: ForgeCacheContext,
    client: ForgeClient,
    replies: Arc<Mutex<HashMap<(String, String), Reply>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    listener: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture { fn drop(&mut self) { self.listener.abort(); } }
async fn serve(mut stream: TcpStream, replies: Arc<Mutex<HashMap<(String, String), Reply>>>, seen: Arc<Mutex<Vec<Seen>>>) {
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    let (header_end, size) = loop {
        let n = stream.read(&mut buffer).await.unwrap();
        if n == 0 { return; }
        bytes.extend_from_slice(&buffer[..n]);
        assert!(bytes.len() <= 512 * 1024);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let header = std::str::from_utf8(&bytes[..end]).unwrap();
            let size = header.lines().find_map(|line| line.split_once(':').filter(|(name, _)| name.eq_ignore_ascii_case("content-length")).map(|(_, size)| size.trim().parse::<usize>().unwrap())).unwrap_or(0);
            break (end + 4, size);
        }
    };
    while bytes.len() < header_end + size {
        let n = stream.read(&mut buffer).await.unwrap();
        if n == 0 { return; }
        bytes.extend_from_slice(&buffer[..n]);
        assert!(bytes.len() <= 512 * 1024);
    }
    let header = std::str::from_utf8(&bytes[..header_end]).unwrap();
    let mut first = header.lines().next().unwrap().split_whitespace();
    let method = first.next().unwrap().to_owned();
    let url = url::Url::parse(&format!("http://fixture.invalid{}", first.next().unwrap())).unwrap();
    let path = url.path().to_owned();
    let reply = replies.lock().get(&(method.clone(), path.clone())).cloned().unwrap_or(Reply {status:404, body:json!({"message":"Not found"}), next:None});
    seen.lock().push(Seen {method, path, query:url.query_pairs().map(|(k,v)| (k.into_owned(), v.into_owned())).collect(), body:bytes[header_end..header_end + size].to_vec()});
    let body = if reply.status == 204 { Vec::new() } else { serde_json::to_vec(&reply.body).unwrap() };
    let next = reply.next.map(|page| format!("X-Next-Page: {page}\r\n")).unwrap_or_default();
    let headers = format!("HTTP/1.1 {} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{next}\r\n", reply.status, body.len());
    stream.write_all(headers.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
}
impl Fixture {
    async fn start(provider: ForgeKind) -> Self {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = origins::default_origin(provider, &format!("http://{}", tcp.local_addr().unwrap())).unwrap();
        let id = match provider { ForgeKind::Github => StableRepositoryId::Github {repository_id:"17".into(), node_id:"R_17".into()}, ForgeKind::Gitlab => StableRepositoryId::Gitlab {project_id:"17".into()} };
        let context = ForgeCacheContext {repository:ForgeRepositoryRef {origin:origin.id.clone(), id}, account:ForgeAccountId("019a12a0-0000-7000-8000-000000000001".into()), authorization_generation:1, binding_generation:Some(1), origin_revision:origin.revision, ca_policy:None};
        let transport = NativeTransport::new(TransportConfig {allow_loopback_http:true, max_read_retries:0, mutation_spacing:Duration::ZERO, requests_per_window:1000, ..Default::default()}).unwrap();
        let client = transport.client(origin.clone(), None, ActorContext::Account {id:context.account.clone(), credential:BearerCredential::new("fixture-account").unwrap()}).unwrap();
        let replies = Arc::new(Mutex::new(HashMap::new()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let task_replies = replies.clone(); let task_seen = seen.clone();
        let listener = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = tcp.accept().await else { return; };
                tokio::spawn(serve(stream, task_replies.clone(), task_seen.clone()));
            }
        });
        let fixture = Self {origin, context, client, replies, seen, listener};
        let repository = if provider == ForgeKind::Github {
            json!({"id":17,"node_id":"R_17","full_name":"team/repo","html_url":format!("{}/team/repo",fixture.origin.web_base)})
        } else {
            json!({"id":17,"path_with_namespace":"team/sub/repo","web_url":format!("{}/team/sub/repo",fixture.origin.web_base),"namespace":{"id":22,"kind":"group"}})
        };
        fixture.set("GET", if provider == ForgeKind::Github {"repositories/17"} else {"projects/17"}, 200, repository);
        fixture.set("GET", "groups/22", 200, json!({"id":22,"parent_id":11}));
        fixture.set("GET", "groups/11", 200, json!({"id":11,"parent_id":null}));
        fixture
    }
    fn path(&self, path: &str) -> String { format!("/api/v{}/{path}", if self.origin.provider == ForgeKind::Github {3} else {4}) }
    fn set(&self, method: &str, path: &str, status: u16, body: Value) {
        self.replies.lock().insert((method.into(), self.path(path)), Reply {status, body, next:None});
    }
    fn page(&self, path: &str, body: Value, next: u32) {
        self.replies.lock().insert(("GET".into(), self.path(path)), Reply {status:200, body, next:Some(next)});
    }
    async fn send(&self, operation: &ForgeVariableWrite, selected: Option<&[u8]>, method: &str, path: &str, status: u16) -> ApiResponse {
        self.set(method, path, status, json!({"value":PRIVATE,"message":PRIVATE}));
        let before = self.seen.lock().iter().filter(|seen| seen.method != "GET").count();
        let prepared = variables::prepare(&self.client, &self.context, operation, selected, &CancellationToken::new()).await.unwrap();
        assert!(prepared.is_mutation());
        assert!(!format!("{prepared:?}").contains(PRIVATE));
        assert_eq!(self.seen.lock().iter().filter(|seen| seen.method != "GET").count(), before, "prepare must not dispatch");
        let response = self.client.request(prepared, &CancellationToken::new()).await.map_err(variables::sanitize_error).unwrap();
        let evidence = variables::receipt(operation, &response).unwrap();
        assert!(!serde_json::to_string(&evidence).unwrap().contains(PRIVATE));
        let seen = self.seen.lock(); let sent = seen.last().unwrap();
        assert_eq!(sent.method, method); assert_eq!(sent.path, self.path(path));
        response
    }
}
fn flags() -> ForgeVariableFlags { ForgeVariableFlags { protected: false, visibility: None, selected_repository_ids: Vec::new(), masked:false, hidden:false, raw:false, environment_scope:"*".into(), description:None } }
fn target(scope: ForgeVariableScope, kind: ForgeVariableKind) -> ForgeVariableTarget { ForgeVariableTarget {scope, kind, key:"DEPLOY_TOKEN".into()} }
fn create(target: ForgeVariableTarget, flags: ForgeVariableFlags) -> ForgeVariableWrite { ForgeVariableWrite::Create {target, flags, selection_id:"selected-file".into()} }
fn update(target: ForgeVariableTarget, flags: ForgeVariableFlags) -> ForgeVariableWrite { ForgeVariableWrite::Update {target, flags, selection_id:"selected-file".into()} }
fn gitlab(secret: bool) -> Value { json!({"key":"DEPLOY_TOKEN","value":PRIVATE,"protected":false,"masked":secret,"hidden":false,"raw":false,"environment_scope":"*","description":null,"variable_type":"env_var"}) }
fn github() -> Value { json!({"name":"DEPLOY_TOKEN","value":PRIVATE,"updated_at":"2026-10-17T00:00:00Z"}) }

#[tokio::test]
async fn gitlab_project_and_ancestor_group_crud_are_metadata_only_and_exactly_filtered() {
    for scope in [ForgeVariableScope::GitlabProject, ForgeVariableScope::GitlabGroup {group_id:"11".into()}] {
        let f = Fixture::start(ForgeKind::Gitlab).await;
        let base = if matches!(scope, ForgeVariableScope::GitlabProject) {"projects/17/variables"} else {"groups/11/variables"};
        let selected = target(scope.clone(), ForgeVariableKind::Variable);
        let detail = format!("{base}/DEPLOY_TOKEN");
        let op = create(selected.clone(), flags());
        f.send(&op, Some(PRIVATE.as_bytes()), "POST", base, 201).await;
        let sent: Value = serde_json::from_slice(&f.seen.lock().last().unwrap().body).unwrap();
        assert_eq!(sent["value"], PRIVATE); assert!(sent.get("hidden").is_none());
        f.set("GET", &detail, 200, gitlab(false));
        f.page(base, json!([gitlab(false), {"key":"OTHER_SECRET","value":PRIVATE,"protected":true,"masked":true,"raw":true,"environment_scope":"production"}]), 2);
        let data = variables::read(&f.client, &f.context, &ForgeVariableRead::List {scope:scope.clone(), kind:ForgeVariableKind::Variable, page:1}, &CancellationToken::new()).await.unwrap();
        assert!(!serde_json::to_string(&data).unwrap().contains(PRIVATE));
        let ForgeVariableData::List {items, next_page} = data else { panic!("expected list") };
        assert_eq!(items.len(), 1); assert_eq!(next_page, Some(2));
        let data = variables::read(&f.client, &f.context, &ForgeVariableRead::Get {target:selected.clone(),environment_scope:None}, &CancellationToken::new()).await.unwrap();
        assert!(!format!("{data:?}").contains(PRIVATE));
        let mut changed = flags(); changed.protected = true; changed.raw = true; changed.description = Some("Deployment".into());
        f.send(&update(selected.clone(), changed.clone()), Some(PRIVATE.as_bytes()), "PUT", &detail, 200).await;
        let requests = f.seen.lock(); let sent = requests.last().unwrap();
        assert!(sent.query.contains(&("filter[environment_scope]".into(), "*".into())));
        let body: Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!(body["protected"], true); assert_eq!(body["raw"], true); assert!(body.get("variable_type").is_none(), "file variable type must be preserved on update");
        drop(requests);
        f.send(&ForgeVariableWrite::Delete {target:selected, flags:flags()}, None, "DELETE", &detail, 204).await;
        assert!(f.seen.lock().last().unwrap().body.is_empty());
    }
}

#[tokio::test]
async fn gitlab_hidden_secret_creation_uses_native_flag_and_never_returns_value() {
    let f = Fixture::start(ForgeKind::Gitlab).await;
    let mut secret_flags = flags(); secret_flags.masked = true; secret_flags.hidden = true;
    let selected = target(ForgeVariableScope::GitlabProject, ForgeVariableKind::Secret);
    f.send(&create(selected.clone(), secret_flags.clone()), Some(PRIVATE.as_bytes()), "POST", "projects/17/variables", 201).await;
    let body: Value = serde_json::from_slice(&f.seen.lock().last().unwrap().body).unwrap();
    assert_eq!(body["masked_and_hidden"], true); assert!(body.get("hidden").is_none());
    let mut hidden = gitlab(true); hidden["hidden"] = json!(true);
    f.set("GET", "projects/17/variables/DEPLOY_TOKEN", 200, hidden.clone());
    f.set("GET", "projects/17/variables", 200, json!([hidden]));
    let data = variables::read(&f.client, &f.context, &ForgeVariableRead::List {scope:ForgeVariableScope::GitlabProject, kind:ForgeVariableKind::Secret, page:1}, &CancellationToken::new()).await.unwrap();
    assert!(!serde_json::to_string(&data).unwrap().contains(PRIVATE));
    let ForgeVariableData::List {items, ..} = data else {panic!("expected list")};
    assert_eq!(items[0].flags, secret_flags);
    f.send(&update(selected.clone(), secret_flags.clone()), Some(PRIVATE.as_bytes()), "PUT", "projects/17/variables/DEPLOY_TOKEN", 200).await;
    f.send(&ForgeVariableWrite::Delete {target:selected, flags:secret_flags}, None, "DELETE", "projects/17/variables/DEPLOY_TOKEN", 204).await;
}

#[tokio::test]
async fn github_repository_and_environment_variables_use_distinct_create_and_update_routes() {
    for scope in [ForgeVariableScope::GithubRepository, ForgeVariableScope::GithubEnvironment {environment:"production/eu".into()}] {
        let f = Fixture::start(ForgeKind::Github).await;
        let base = if matches!(scope, ForgeVariableScope::GithubRepository) {"repos/team/repo/actions/variables"} else {"repos/team/repo/environments/production%2Feu/variables"};
        let selected = target(scope.clone(), ForgeVariableKind::Variable);
        f.send(&create(selected.clone(), flags()), Some(PRIVATE.as_bytes()), "POST", base, 201).await;
        let body: Value = serde_json::from_slice(&f.seen.lock().last().unwrap().body).unwrap();
        assert_eq!(body, json!({"name":"DEPLOY_TOKEN","value":PRIVATE}));
        let detail = format!("{base}/DEPLOY_TOKEN");
        f.set("GET", &detail, 200, github());
        f.set("GET", base, 200, json!({"total_count":1,"variables":[github()]}));
        for request in [ForgeVariableRead::List {scope:scope.clone(),kind:ForgeVariableKind::Variable,page:1}, ForgeVariableRead::Get {target:selected.clone(),environment_scope:None}] {
            let data = variables::read(&f.client, &f.context, &request, &CancellationToken::new()).await.unwrap();
            assert!(!serde_json::to_string(&data).unwrap().contains(PRIVATE));
        }
        f.send(&update(selected.clone(), flags()), Some(PRIVATE.as_bytes()), "PATCH", &detail, 204).await;
        f.send(&ForgeVariableWrite::Delete {target:selected, flags:flags()}, None, "DELETE", &detail, 204).await;
    }
}

#[tokio::test]
async fn github_secrets_are_sealed_to_endpoint_public_key_and_final_preflight_does_not_encrypt() {
    for scope in [ForgeVariableScope::GithubRepository, ForgeVariableScope::GithubEnvironment {environment:"production".into()}] {
        let f = Fixture::start(ForgeKind::Github).await;
        let base = if matches!(scope, ForgeVariableScope::GithubRepository) {"repos/team/repo/actions/secrets"} else {"repos/team/repo/environments/production/secrets"};
        let detail = format!("{base}/DEPLOY_TOKEN");
        let secret = crypto_box::SecretKey::generate(&mut crypto_box::aead::OsRng);
        f.set("GET", &format!("{base}/public-key"), 200, json!({"key_id":"0123456789","key":STANDARD.encode(secret.public_key().as_bytes())}));
        let selected = target(scope.clone(), ForgeVariableKind::Secret);
        f.send(&create(selected.clone(), flags()), Some(PRIVATE.as_bytes()), "PUT", &detail, 201).await;
        let body: Value = serde_json::from_slice(&f.seen.lock().last().unwrap().body).unwrap();
        assert_eq!(body["key_id"], "0123456789"); assert!(body.get("value").is_none());
        assert!(!String::from_utf8(f.seen.lock().last().unwrap().body.clone()).unwrap().contains(PRIVATE));
        let ciphertext = STANDARD.decode(body["encrypted_value"].as_str().unwrap()).unwrap();
        assert_eq!(secret.unseal(&ciphertext).unwrap(), PRIVATE.as_bytes());
        f.set("GET", &detail, 200, github());
        f.set("GET", base, 200, json!({"total_count":1,"secrets":[github()]}));
        let metadata = variables::read(&f.client, &f.context, &ForgeVariableRead::List {scope,kind:ForgeVariableKind::Secret,page:1}, &CancellationToken::new()).await.unwrap();
        assert!(!serde_json::to_string(&metadata).unwrap().contains(PRIVATE));
        let op = update(selected.clone(), flags());
        f.send(&op, Some(PRIVATE.as_bytes()), "PUT", &detail, 204).await;
        let key_reads = f.seen.lock().iter().filter(|request| request.path.ends_with("/public-key")).count();
        variables::preflight(&f.client, &f.context, &op, &CancellationToken::new()).await.unwrap();
        assert_eq!(f.seen.lock().iter().filter(|request| request.path.ends_with("/public-key")).count(), key_reads);
        f.send(&ForgeVariableWrite::Delete {target:selected, flags:flags()}, None, "DELETE", &detail, 204).await;
    }
}

#[tokio::test]
async fn unrelated_groups_stale_context_and_group_cycles_never_reach_variable_endpoints() {
    let f = Fixture::start(ForgeKind::Gitlab).await;
    let selected = target(ForgeVariableScope::GitlabGroup {group_id:"99".into()}, ForgeVariableKind::Variable);
    let request = ForgeVariableRead::Get {target:selected.clone(),environment_scope:None};
    assert!(matches!(variables::read(&f.client, &f.context, &request, &CancellationToken::new()).await, Err(ForgeError::PermissionDenied(_))));
    assert!(matches!(variables::prepare(&f.client, &f.context, &create(selected, flags()), Some(PRIVATE.as_bytes()), &CancellationToken::new()).await, Err(ForgeError::PermissionDenied(_))));
    assert!(!f.seen.lock().iter().any(|request| request.path.contains("variables") || request.path.ends_with("groups/99")));
    f.set("GET", "groups/11", 200, json!({"id":11,"parent_id":22}));
    assert!(variables::read(&f.client, &f.context, &request, &CancellationToken::new()).await.is_err());
    let before = f.seen.lock().len(); let mut context = f.context.clone(); context.origin_revision += 1;
    assert!(matches!(variables::read(&f.client, &context, &request, &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
    assert_eq!(f.seen.lock().len(), before);
}

#[tokio::test]
async fn existence_checks_fail_closed_and_selected_values_are_bounded_before_network() {
    for provider in [ForgeKind::Gitlab, ForgeKind::Github] {
        let f = Fixture::start(provider).await;
        let (scope, path, metadata) = if provider == ForgeKind::Gitlab {(ForgeVariableScope::GitlabProject,"projects/17/variables/DEPLOY_TOKEN",gitlab(false))} else {(ForgeVariableScope::GithubRepository,"repos/team/repo/actions/variables/DEPLOY_TOKEN",github())};
        let selected = target(scope, ForgeVariableKind::Variable);
        let create = create(selected.clone(), flags());
        assert!(variables::prepare(&f.client, &f.context, &update(selected.clone(), flags()), Some(PRIVATE.as_bytes()), &CancellationToken::new()).await.is_err());
        assert!(variables::prepare(&f.client, &f.context, &ForgeVariableWrite::Delete {target:selected.clone(),flags:flags()}, None, &CancellationToken::new()).await.is_err());
        f.set("GET", path, 200, metadata);
        assert!(matches!(variables::prepare(&f.client, &f.context, &create, Some(PRIVATE.as_bytes()), &CancellationToken::new()).await, Err(ForgeError::Conflict(_))));
        let before = f.seen.lock().len();
        for bytes in [vec![b'x'; if provider == ForgeKind::Github {48*1024+1} else {10_001}], vec![0xff], b"nul\0byte".to_vec()] {
            let error = variables::prepare(&f.client, &f.context, &create, Some(&bytes), &CancellationToken::new()).await.unwrap_err();
            assert!(!error.to_string().contains(PRIVATE));
        }
        assert!(variables::prepare(&f.client, &f.context, &create, None, &CancellationToken::new()).await.is_err());
        assert_eq!(f.seen.lock().len(), before);
        assert!(f.seen.lock().iter().all(|request| request.method == "GET"));
    }
}

#[tokio::test]
async fn malicious_provider_value_echoes_are_absent_from_metadata_receipts_and_errors() {
    for provider in [ForgeKind::Gitlab, ForgeKind::Github] {
        let f = Fixture::start(provider).await;
        let (scope, detail, list) = if provider == ForgeKind::Gitlab {(ForgeVariableScope::GitlabProject,"projects/17/variables/DEPLOY_TOKEN","projects/17/variables")} else {(ForgeVariableScope::GithubRepository,"repos/team/repo/actions/variables/DEPLOY_TOKEN","repos/team/repo/actions/variables")};
        let selected = target(scope.clone(), ForgeVariableKind::Variable);
        for code in [400,401,403,404,409,422,500] {
            f.set("GET", detail, code, json!({"value":PRIVATE,"message":format!("invalid value {PRIVATE}")}));
            f.set("GET", list, code, json!({"value":PRIVATE,"message":PRIVATE}));
            for request in [ForgeVariableRead::Get {target:selected.clone(),environment_scope:None},ForgeVariableRead::List {scope:scope.clone(),kind:ForgeVariableKind::Variable,page:1}] {
                let error = variables::read(&f.client, &f.context, &request, &CancellationToken::new()).await.unwrap_err();
                assert!(!format!("{error:?}").contains(PRIVATE));
            }
            let response = ApiResponse {status:code,headers:Default::default(),body:ApiBody::Bytes(serde_json::to_vec(&json!({"message":PRIVATE,"value":PRIVATE})).unwrap()),validators:Default::default(),truncation:None};
            let error = variables::receipt(&update(selected.clone(), flags()), &response).unwrap_err();
            assert!(!format!("{error:?}").contains(PRIVATE));
        }
        // Successful mutation bodies are deliberately not decoded, even malformed/private ones.
        let response = ApiResponse {status:if provider == ForgeKind::Github {204} else {200}, headers:Default::default(),body:ApiBody::Bytes(PRIVATE.as_bytes().to_vec()),validators:Default::default(),truncation:None};
        let evidence = variables::receipt(&update(selected, flags()), &response).unwrap();
        assert!(!serde_json::to_string(&evidence).unwrap().contains(PRIVATE));
    }
}

struct TransportFailure {origin:ForgeOrigin}
impl ForgeRequester for TransportFailure {
    fn origin(&self) -> &ForgeOrigin { &self.origin }
    async fn request(&self, _:ApiRequest, _: &CancellationToken) -> Result<ApiResponse, ForgeError> { Err(ForgeError::UnknownOutcome(format!("transport echoed {PRIVATE}"))) }
}
#[tokio::test]
async fn arbitrary_requester_failures_are_sanitized_without_losing_outcome_classification() {
    let f = Fixture::start(ForgeKind::Github).await;
    let requester = TransportFailure {origin:f.origin.clone()};
    let selected = target(ForgeVariableScope::GithubRepository, ForgeVariableKind::Secret);
    let op = create(selected.clone(), flags());
    for error in [
        variables::read(&requester, &f.context, &ForgeVariableRead::Get {target:selected,environment_scope:None}, &CancellationToken::new()).await.unwrap_err(),
        variables::prepare(&requester, &f.context, &op, Some(PRIVATE.as_bytes()), &CancellationToken::new()).await.unwrap_err(),
        variables::preflight(&requester, &f.context, &op, &CancellationToken::new()).await.unwrap_err(),
    ] {
        assert!(matches!(error, ForgeError::UnknownOutcome(_)));
        assert!(!error.to_string().contains(PRIVATE));
    }
    for error in [ForgeError::Input(PRIVATE.into()),ForgeError::Auth(PRIVATE.into()),ForgeError::PermissionDenied(PRIVATE.into()),ForgeError::Unsupported(PRIVATE.into()),ForgeError::Conflict(PRIVATE.into()),ForgeError::UnknownOutcome(PRIVATE.into()),ForgeError::NotFound(PRIVATE.into()),ForgeError::RateLimited { message: PRIVATE.into(), retry_after_ms: Some(30_001) },ForgeError::Cancelled(PRIVATE.into()),ForgeError::Failed(PRIVATE.into())] {
        let code = error.code(); let sanitized = variables::sanitize_error(error);
        assert_eq!(sanitized.code(),code); assert!(!format!("{sanitized:?}").contains(PRIVATE));
        if let ForgeError::RateLimited { retry_after_ms, .. } = sanitized { assert_eq!(retry_after_ms, Some(30_001)); }
    }
}

#[tokio::test]
async fn gitlab_duplicate_keys_require_exact_environment_filter_and_scope_echo_agreement() {
    let f = Fixture::start(ForgeKind::Gitlab).await;
    let selected = target(ForgeVariableScope::GitlabProject, ForgeVariableKind::Variable);
    let path = "projects/17/variables/DEPLOY_TOKEN";
    f.set("GET", path, 400, json!({"message":format!("multiple keys {PRIVATE}")}));
    let request = ForgeVariableRead::Get {target:selected.clone(),environment_scope:None};
    let error = variables::read(&f.client, &f.context, &request, &CancellationToken::new()).await.unwrap_err();
    assert!(!error.to_string().contains(PRIVATE));
    let mut production = gitlab(false); production["environment_scope"] = json!("production/*");
    f.set("GET", path, 200, production);
    let request = ForgeVariableRead::Get {target:selected.clone(),environment_scope:Some("production/*".into())};
    let data = variables::read(&f.client, &f.context, &request, &CancellationToken::new()).await.unwrap();
    let ForgeVariableData::Detail(metadata) = data else {panic!("expected detail")};
    assert_eq!(metadata.flags.environment_scope,"production/*");
    assert!(f.seen.lock().last().unwrap().query.contains(&("filter[environment_scope]".into(),"production/*".into())));
    let mut scoped_flags = flags(); scoped_flags.environment_scope = "production/*".into();
    f.send(&update(selected.clone(),scoped_flags.clone()),Some(PRIVATE.as_bytes()),"PUT",path,200).await;
    assert!(f.seen.lock().last().unwrap().query.contains(&("filter[environment_scope]".into(),"production/*".into())));
    f.send(&ForgeVariableWrite::Delete {target:selected,flags:scoped_flags},None,"DELETE",path,204).await;
    f.set("GET",path,200,gitlab(false));
    assert!(matches!(variables::read(&f.client,&f.context,&request,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
}

#[tokio::test]
async fn environment_filter_validation_happens_before_provider_io() {
    for provider in [ForgeKind::Gitlab,ForgeKind::Github] {
        let f = Fixture::start(provider).await;
        let scope = if provider == ForgeKind::Github {ForgeVariableScope::GithubRepository} else {ForgeVariableScope::GitlabProject};
        let selected = target(scope,ForgeVariableKind::Variable);
        let mut scopes = vec![String::new(),"x".repeat(256),"production\n".into()];
        if provider == ForgeKind::Github { scopes.push("production".into()); }
        for scope in scopes {
            let request = ForgeVariableRead::Get {target:selected.clone(),environment_scope:Some(scope)};
            assert!(matches!(variables::read(&f.client,&f.context,&request,&CancellationToken::new()).await,Err(ForgeError::Input(_))));
        }
        assert!(f.seen.lock().is_empty());
    }
}

#[tokio::test]
async fn github_key_identity_is_case_insensitive_but_gitlab_is_not() {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let f = Fixture::start(provider).await;
        let scope = if provider == ForgeKind::Github {ForgeVariableScope::GithubRepository} else {ForgeVariableScope::GitlabProject};
        let mut selected = target(scope,ForgeVariableKind::Variable); selected.key = "deploy_token".into();
        let path = if provider == ForgeKind::Github {"repos/team/repo/actions/variables/deploy_token"} else {"projects/17/variables/deploy_token"};
        f.set("GET",path,200,if provider == ForgeKind::Github {github()} else {gitlab(false)});
        let result = variables::preflight(&f.client,&f.context,&update(selected,flags()),&CancellationToken::new()).await;
        if provider == ForgeKind::Github {assert!(result.is_ok());} else {assert!(matches!(result,Err(ForgeError::Conflict(_))));}
    }
}

fn organization_owner(id: u64, login: &str) -> Value { json!({"id":id,"login":login,"type":"Organization"}) }
fn enable_organization(f: &Fixture) {
    let mut repository = f.replies.lock()[&("GET".into(),f.path("repositories/17"))].body.clone();
    repository["owner"] = organization_owner(77,"team");
    f.set("GET","repositories/17",200,repository);
    for id in [18,19] { f.set("GET",&format!("repositories/{id}"),200,json!({"id":id,"owner":organization_owner(77,"team")})); }
}
fn org_flags(visibility: ForgeVariableVisibility, ids: &[&str]) -> ForgeVariableFlags {
    let mut flags = flags(); flags.visibility = Some(visibility); flags.selected_repository_ids = ids.iter().map(|id| (*id).into()).collect(); flags
}
fn org_metadata(visibility: ForgeVariableVisibility) -> Value {
    let mut value = github(); value["visibility"] = serde_json::to_value(visibility).unwrap(); value["selected_repositories_url"] = json!(format!("https://untrusted.invalid/{PRIVATE}")); value
}
fn selected_inventory(ids: &[u64]) -> Value {
    json!({"total_count":ids.len(),"repositories":ids.iter().map(|id|json!({"id":id,"owner":organization_owner(77,"team"),"value":PRIVATE})).collect::<Vec<_>>()})
}

#[tokio::test]
async fn instance_admin_variable_and_secret_crud_omit_project_only_fields() {
    for kind in [ForgeVariableKind::Variable,ForgeVariableKind::Secret] {
        let f = Fixture::start(ForgeKind::Gitlab).await;
        f.set("GET","user",200,json!({"id":19,"is_admin":true}));
        let selected = target(ForgeVariableScope::GitlabInstance,kind);
        let mut expected = flags(); expected.masked = kind == ForgeVariableKind::Secret;
        f.send(&create(selected.clone(),expected.clone()),Some(PRIVATE.as_bytes()),"POST","admin/ci/variables",201).await;
        let body: Value = serde_json::from_slice(&f.seen.lock().last().unwrap().body).unwrap();
        for field in ["environment_scope","hidden","masked_and_hidden","visibility","selected_repository_ids"] { assert!(body.get(field).is_none(),"instance does not support {field}"); }
        let mut value = gitlab(kind == ForgeVariableKind::Secret); value.as_object_mut().unwrap().remove("environment_scope");
        f.set("GET","admin/ci/variables/DEPLOY_TOKEN",200,value.clone());
        f.set("GET","admin/ci/variables",200,json!([value]));
        for request in [ForgeVariableRead::List {scope:ForgeVariableScope::GitlabInstance,kind,page:1},ForgeVariableRead::Get {target:selected.clone(),environment_scope:None}] {
            let data = variables::read(&f.client,&f.context,&request,&CancellationToken::new()).await.unwrap();
            assert!(!serde_json::to_string(&data).unwrap().contains(PRIVATE));
        }
        f.send(&update(selected.clone(),expected.clone()),Some(PRIVATE.as_bytes()),"PUT","admin/ci/variables/DEPLOY_TOKEN",200).await;
        assert!(f.seen.lock().last().unwrap().query.is_empty());
        f.send(&ForgeVariableWrite::Delete {target:selected,flags:expected},None,"DELETE","admin/ci/variables/DEPLOY_TOKEN",204).await;
        assert!(f.seen.lock().last().unwrap().query.is_empty());
    }
}

#[tokio::test]
async fn instance_administrator_evidence_is_required_for_reads_preflight_and_writes() {
    let f = Fixture::start(ForgeKind::Gitlab).await;
    let selected = target(ForgeVariableScope::GitlabInstance,ForgeVariableKind::Variable);
    let operation = create(selected.clone(),flags());
    for user in [json!({"id":19}),json!({"id":19,"is_admin":false})] {
        f.set("GET","user",200,user);
        assert!(matches!(variables::read(&f.client,&f.context,&ForgeVariableRead::Get {target:selected.clone(),environment_scope:None},&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
        assert!(matches!(variables::preflight(&f.client,&f.context,&operation,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
        assert!(matches!(variables::prepare(&f.client,&f.context,&operation,Some(PRIVATE.as_bytes()),&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
    }
    assert!(!f.seen.lock().iter().any(|request|request.path.contains("/admin/ci/")));
    let before = f.seen.lock().len();
    for environment_scope in [Some("*".into()),Some("production".into())] {
        assert!(matches!(variables::read(&f.client,&f.context,&ForgeVariableRead::Get {target:selected.clone(),environment_scope},&CancellationToken::new()).await,Err(ForgeError::Input(_))));
    }
    let mut invalid = flags(); invalid.environment_scope = "production".into();
    assert!(variables::prepare(&f.client,&f.context,&create(selected.clone(),invalid),Some(PRIVATE.as_bytes()),&CancellationToken::new()).await.is_err());
    let mut invalid = flags(); invalid.masked = true; invalid.hidden = true;
    assert!(variables::prepare(&f.client,&f.context,&create(target(ForgeVariableScope::GitlabInstance,ForgeVariableKind::Secret),invalid),Some(PRIVATE.as_bytes()),&CancellationToken::new()).await.is_err());
    let oversized = vec![b'x';10_001];
    assert!(variables::prepare(&f.client,&f.context,&operation,Some(&oversized),&CancellationToken::new()).await.is_err());
    assert_eq!(f.seen.lock().len(),before);
}

#[tokio::test]
async fn organization_variable_and_secret_crud_preserve_visibility_and_exact_repository_selection() {
    for kind in [ForgeVariableKind::Variable,ForgeVariableKind::Secret] {
        for visibility in [ForgeVariableVisibility::All,ForgeVariableVisibility::Private,ForgeVariableVisibility::Selected] {
            let f = Fixture::start(ForgeKind::Github).await; enable_organization(&f);
            let selected = target(ForgeVariableScope::GithubOrganization {organization:"team".into()},kind);
            let base = if kind == ForgeVariableKind::Secret {"orgs/team/actions/secrets"} else {"orgs/team/actions/variables"};
            let detail = format!("{base}/DEPLOY_TOKEN");
            let ids: &[&str] = if visibility == ForgeVariableVisibility::Selected {&["17","18"]} else {&[]};
            let expected = org_flags(visibility,ids);
            let secret = crypto_box::SecretKey::generate(&mut crypto_box::aead::OsRng);
            f.set("GET",&format!("{base}/public-key"),200,json!({"key_id":"org-key","key":STANDARD.encode(secret.public_key().as_bytes())}));
            f.send(&create(selected.clone(),expected.clone()),Some(PRIVATE.as_bytes()),if kind == ForgeVariableKind::Secret {"PUT"} else {"POST"},if kind == ForgeVariableKind::Secret {&detail} else {base},201).await;
            let body: Value = serde_json::from_slice(&f.seen.lock().last().unwrap().body).unwrap();
            assert_eq!(body["visibility"],serde_json::to_value(visibility).unwrap());
            if visibility == ForgeVariableVisibility::Selected {assert_eq!(body["selected_repository_ids"],json!([17,18]));} else {assert!(body.get("selected_repository_ids").is_none());}
            if kind == ForgeVariableKind::Secret {
                let ciphertext = STANDARD.decode(body["encrypted_value"].as_str().unwrap()).unwrap();
                assert_eq!(secret.unseal(&ciphertext).unwrap(),PRIVATE.as_bytes());
                assert!(body.get("value").is_none());
            } else {assert_eq!(body["value"],PRIVATE);}
            f.set("GET",&detail,200,org_metadata(visibility));
            f.set("GET",&format!("{detail}/repositories"),200,selected_inventory(&[17,18]));
            f.set("GET",base,200,if kind == ForgeVariableKind::Secret {json!({"total_count":1,"secrets":[org_metadata(visibility)]})} else {json!({"total_count":1,"variables":[org_metadata(visibility)]})});
            for request in [ForgeVariableRead::List {scope:selected.scope.clone(),kind,page:1},ForgeVariableRead::Get {target:selected.clone(),environment_scope:None}] {
                let data = variables::read(&f.client,&f.context,&request,&CancellationToken::new()).await.unwrap();
                assert!(!serde_json::to_string(&data).unwrap().contains(PRIVATE));
                let metadata = match data {ForgeVariableData::List {items,..} => items.into_iter().next().unwrap(),ForgeVariableData::Detail(item) => item};
                assert_eq!(metadata.flags,expected);
            }
            let changed = match visibility {
                ForgeVariableVisibility::All => org_flags(ForgeVariableVisibility::Private,&[]),
                ForgeVariableVisibility::Private => org_flags(ForgeVariableVisibility::Selected,&["19"]),
                ForgeVariableVisibility::Selected => org_flags(ForgeVariableVisibility::All,&[]),
            };
            let op = update(selected.clone(),changed.clone());
            f.send(&op,Some(PRIVATE.as_bytes()),if kind == ForgeVariableKind::Secret {"PUT"} else {"PATCH"},&detail,204).await;
            let body: Value = serde_json::from_slice(&f.seen.lock().last().unwrap().body).unwrap();
            assert_eq!(body["visibility"],serde_json::to_value(changed.visibility).unwrap());
            if changed.visibility == Some(ForgeVariableVisibility::Selected) {assert_eq!(body["selected_repository_ids"],json!([19]));} else {assert!(body.get("selected_repository_ids").is_none());}
            f.set("GET",&detail,200,org_metadata(changed.visibility.unwrap()));
            f.set("GET",&format!("{detail}/repositories"),200,selected_inventory(&[19]));
            let key_reads = f.seen.lock().iter().filter(|request|request.path.ends_with("/public-key")).count();
            variables::preflight(&f.client,&f.context,&op,&CancellationToken::new()).await.unwrap();
            assert_eq!(f.seen.lock().iter().filter(|request|request.path.ends_with("/public-key")).count(),key_reads);
            f.send(&ForgeVariableWrite::Delete {target:selected,flags:changed},None,"DELETE",&detail,204).await;
        }
    }
}

#[tokio::test]
async fn organization_authority_cannot_escape_selected_repository_owner_or_native_id() {
    let f = Fixture::start(ForgeKind::Github).await; enable_organization(&f);
    let selected = target(ForgeVariableScope::GithubOrganization {organization:"other".into()},ForgeVariableKind::Variable);
    let error = variables::prepare(&f.client,&f.context,&create(selected,org_flags(ForgeVariableVisibility::All,&[])),Some(PRIVATE.as_bytes()),&CancellationToken::new()).await.unwrap_err();
    assert!(matches!(error,ForgeError::PermissionDenied(_)));
    let root = f.replies.lock()[&("GET".into(),f.path("repositories/17"))].body.clone();
    for owner in [json!({"id":77,"login":"team","type":"User"}),organization_owner(77,"other")] {
        let mut repository = root.clone(); repository["owner"] = owner;
        f.set("GET","repositories/17",200,repository);
        let request = ForgeVariableRead::List {scope:ForgeVariableScope::GithubOrganization {organization:"team".into()},kind:ForgeVariableKind::Variable,page:1};
        assert!(matches!(variables::read(&f.client,&f.context,&request,&CancellationToken::new()).await,Err(ForgeError::PermissionDenied(_))));
    }
    f.set("GET","repositories/17",200,root);
    let operation = create(target(ForgeVariableScope::GithubOrganization {organization:"team".into()},ForgeVariableKind::Variable),org_flags(ForgeVariableVisibility::Selected,&["18"]));
    for repository in [json!({"id":18,"owner":organization_owner(88,"team")}),json!({"id":18,"owner":organization_owner(77,"other")}),json!({"id":18,"owner":{"id":77,"login":"team","type":"User"}}),json!({"id":19,"owner":organization_owner(77,"team")})] {
        f.set("GET","repositories/18",200,repository);
        assert!(variables::prepare(&f.client,&f.context,&operation,Some(PRIVATE.as_bytes()),&CancellationToken::new()).await.is_err());
    }
    assert!(!f.seen.lock().iter().any(|request|request.path.contains("/orgs/")));
    assert!(f.seen.lock().iter().all(|request|request.method == "GET"));
}

#[tokio::test]
async fn organization_selected_repository_metadata_is_complete_unique_and_same_owner() {
    let f = Fixture::start(ForgeKind::Github).await; enable_organization(&f);
    let selected = target(ForgeVariableScope::GithubOrganization {organization:"team".into()},ForgeVariableKind::Secret);
    let detail = "orgs/team/actions/secrets/DEPLOY_TOKEN";
    f.set("GET",detail,200,org_metadata(ForgeVariableVisibility::Selected));
    let request = ForgeVariableRead::Get {target:selected.clone(),environment_scope:None};
    for inventory in [json!({"total_count":1,"repositories":[{"id":18,"owner":organization_owner(88,"other"),"value":PRIVATE}]}),json!({"total_count":2,"repositories":[{"id":18,"owner":organization_owner(77,"team")},{"id":18,"owner":organization_owner(77,"team")}]}),json!({"total_count":2,"repositories":[{"id":18,"owner":organization_owner(77,"team")}]}),json!({"total_count":101,"repositories":[]})] {
        f.set("GET",&format!("{detail}/repositories"),200,inventory);
        let error = variables::read(&f.client,&f.context,&request,&CancellationToken::new()).await.unwrap_err();
        assert!(!format!("{error:?}").contains(PRIVATE));
    }
    f.page(&format!("{detail}/repositories"),selected_inventory(&[18]),2);
    assert!(variables::read(&f.client,&f.context,&request,&CancellationToken::new()).await.is_err());
    f.set("GET",&format!("{detail}/repositories"),200,selected_inventory(&[18]));
    let delete = ForgeVariableWrite::Delete {target:selected,flags:org_flags(ForgeVariableVisibility::Selected,&["19"])};
    assert!(matches!(variables::prepare(&f.client,&f.context,&delete,None,&CancellationToken::new()).await,Err(ForgeError::Conflict(_))));
}

#[tokio::test]
async fn expanded_scopes_keep_selected_values_bounded_and_provider_echoes_private() {
    for provider in [ForgeKind::Gitlab,ForgeKind::Github] {
        let f = Fixture::start(provider).await;
        let scope = if provider == ForgeKind::Github {enable_organization(&f);ForgeVariableScope::GithubOrganization {organization:"team".into()}} else {f.set("GET","user",200,json!({"id":19,"is_admin":true}));ForgeVariableScope::GitlabInstance};
        let flags = if provider == ForgeKind::Github {org_flags(ForgeVariableVisibility::All,&[])} else {flags()};
        let selected = target(scope,ForgeVariableKind::Variable);
        let op = create(selected.clone(),flags);
        let oversized = vec![b'x';if provider == ForgeKind::Github {48*1024+1} else {10_001}];
        assert!(variables::prepare(&f.client,&f.context,&op,Some(&oversized),&CancellationToken::new()).await.is_err());
        assert!(f.seen.lock().is_empty());
        let path = if provider == ForgeKind::Github {"orgs/team/actions/variables/DEPLOY_TOKEN"} else {"admin/ci/variables/DEPLOY_TOKEN"};
        for code in [400,403,500] {
            f.set("GET",path,code,json!({"message":PRIVATE,"value":PRIVATE}));
            let error = variables::preflight(&f.client,&f.context,&op,&CancellationToken::new()).await.unwrap_err();
            assert!(!format!("{error:?}").contains(PRIVATE));
        }
    }
}

#[tokio::test]
async fn expanded_scopes_accept_exact_native_value_limits() {
    let instance = Fixture::start(ForgeKind::Gitlab).await;
    instance.set("GET","user",200,json!({"id":19,"is_admin":true}));
    let value = vec![b'x';10_000];
    let selected = target(ForgeVariableScope::GitlabInstance,ForgeVariableKind::Variable);
    instance.send(&create(selected,flags()),Some(&value),"POST","admin/ci/variables",201).await;
    let organization = Fixture::start(ForgeKind::Github).await; enable_organization(&organization);
    let secret = crypto_box::SecretKey::generate(&mut crypto_box::aead::OsRng);
    organization.set("GET","orgs/team/actions/secrets/public-key",200,json!({"key_id":"org-key","key":STANDARD.encode(secret.public_key().as_bytes())}));
    let value = vec![b'x';48*1024];
    let selected = target(ForgeVariableScope::GithubOrganization {organization:"team".into()},ForgeVariableKind::Secret);
    organization.send(&create(selected,org_flags(ForgeVariableVisibility::Private,&[])),Some(&value),"PUT","orgs/team/actions/secrets/DEPLOY_TOKEN",201).await;
    let body: Value = serde_json::from_slice(&organization.seen.lock().last().unwrap().body).unwrap();
    let ciphertext = STANDARD.decode(body["encrypted_value"].as_str().unwrap()).unwrap();
    assert_eq!(secret.unseal(&ciphertext).unwrap(),value);
}

#[tokio::test]
async fn gitlab_character_limit_accepts_multibyte_values_without_weakening_byte_bound() {
    for scope in [ForgeVariableScope::GitlabProject,ForgeVariableScope::GitlabGroup {group_id:"11".into()},ForgeVariableScope::GitlabInstance] {
        let f = Fixture::start(ForgeKind::Gitlab).await;
        f.set("GET","user",200,json!({"id":19,"is_admin":true}));
        let path = match scope {ForgeVariableScope::GitlabProject => "projects/17/variables",ForgeVariableScope::GitlabGroup {..} => "groups/11/variables",ForgeVariableScope::GitlabInstance => "admin/ci/variables",_ => unreachable!()};
        let operation = create(target(scope,ForgeVariableKind::Variable),flags());
        let value = "\u{10348}".repeat(10_000);
        f.send(&operation,Some(value.as_bytes()),"POST",path,201).await;
        let body: Value = serde_json::from_slice(&f.seen.lock().last().unwrap().body).unwrap();
        assert_eq!(body["value"].as_str().unwrap().chars().count(),10_000);
        assert_eq!(body["value"].as_str().unwrap().len(),40_000);
        let before = f.seen.lock().len();
        let oversized = "é".repeat(10_001);
        assert!(variables::prepare(&f.client,&f.context,&operation,Some(oversized.as_bytes()),&CancellationToken::new()).await.is_err());
        assert_eq!(f.seen.lock().len(),before);
    }
}

#[tokio::test]
async fn gitlab_updates_can_change_masking_without_changing_key_identity() {
    for masked in [true, false] {
        let fixture = Fixture::start(ForgeKind::Gitlab).await;
        fixture.set("GET", "projects/17/variables/DEPLOY_TOKEN", 200, gitlab(!masked));
        let mut replacement = flags();
        replacement.masked = masked;
        let selected = target(ForgeVariableScope::GitlabProject, if masked { ForgeVariableKind::Secret } else { ForgeVariableKind::Variable });
        fixture.send(&update(selected, replacement), Some(PRIVATE.as_bytes()), "PUT", "projects/17/variables/DEPLOY_TOKEN", 200).await;
        let request: Value = serde_json::from_slice(&fixture.seen.lock().last().unwrap().body).unwrap();
        assert_eq!(request["masked"], masked);
    }
}
