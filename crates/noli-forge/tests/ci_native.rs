//! Controlled TLS providers exercise the production native reader, not a substitute decoder.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "support/ci_data_fixture.rs"] pub mod data;
#[path = "support/ci_actions_fixture.rs"] pub mod actions;
#[path = "support/variables_fixture.rs"] pub mod variables;
#[path = "support/ci_caches_fixture.rs"] pub mod caches;
use std::{collections::BTreeMap, sync::Arc};
use noli_forge::{forge_ci, transport::{ActorContext, BearerCredential, CaTrust, ForgeClient, NativeTransport, TransportConfig}};
use noli_ui_api::*;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::Notify};
use tokio_rustls::{TlsAcceptor, rustls};
use tokio_util::sync::CancellationToken;
pub type Result<T, E = Box<dyn std::error::Error + Send + Sync>> = std::result::Result<T, E>;
pub const SHA: &str = "1111111111111111111111111111111111111111";
pub const TOKEN: &str = "disposable-ci-fixture-180";
pub const TOKEN_B: &str = "disposable-ci-fixture-180-second-actor";
pub const SYNTHETIC_CASES: [(&str, &str); 2] = [
    ("2222222222222222222222222222222222222222", "refs/merge-requests/17/merge"),
    ("3333333333333333333333333333333333333333", "refs/merge-requests/17/train"),
];
#[derive(Clone)]
pub struct Reply { pub status: u16, pub body: Value, pub link: Option<String> }
pub struct ReadGate { pub suffix: String, pub entered: Notify, pub release: Notify }
#[derive(Clone, Copy)]
pub struct RateLimit { pub remaining: u32, pub limit: u32, pub reset: u64 }
pub struct Fixture {
    pub origin: ForgeOrigin, pub pem: String, pub replies: Arc<Mutex<BTreeMap<String, Reply>>>,
    pub seen: Arc<Mutex<Vec<String>>>, gate: Arc<Mutex<Option<Arc<ReadGate>>>>, stop: CancellationToken,
    pub rate_limits: Arc<Mutex<BTreeMap<String, RateLimit>>>,
    pub data: Arc<data::DataFixture>,
    pub actions: Arc<actions::ActionFixture>,
    pub variables: Arc<variables::VariableFixture>,
}
impl Drop for Fixture { fn drop(&mut self) { self.stop.cancel(); } }
impl Fixture {
    pub async fn start(provider: ForgeKind) -> Result<Self> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let ca_key = rcgen::KeyPair::generate()?;
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new())?;
        // Its own name: Windows takes a leaf whose issuer equals its subject (rcgen's default for both) as self-signed.
        ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Noli test CA");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key)?; let pem = ca.pem(); let trust = CaTrust::from_pem(pem.as_bytes())?;
        let key = rcgen::KeyPair::generate()?;
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])?.signed_by(&key, &rcgen::Issuer::from_params(&ca_params, &ca_key))?;
        let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![cert.der().clone()], rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into())?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("https://{}", listener.local_addr()?);
        let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(base.clone()), provider, web_base: base.clone(), rest_base: format!("{base}/api/{}", if provider == ForgeKind::Github { "v3" } else { "v4" }), graphql_base: None, ca_policy: Some(trust.policy_ref()), revision: 1 };
        let fixture = Self { origin, pem, replies: Default::default(), seen: Default::default(), gate: Default::default(), stop: CancellationToken::new(), data: Default::default(), actions: Default::default(), variables: Default::default(), rate_limits: Default::default() };
        fixture.seed();
        data::seed(&fixture);
        let data = fixture.data.clone();
        let actions = fixture.actions.clone();
        let variables = fixture.variables.clone();
        let replies = fixture.replies.clone(); let seen = fixture.seen.clone(); let gate = fixture.gate.clone(); let stop = fixture.stop.clone();
        let rate_limits = fixture.rate_limits.clone();
        tokio::spawn(async move { loop {
            let accepted = tokio::select! { _ = stop.cancelled() => return, result = listener.accept() => result };
            let Ok((socket, _)) = accepted else { return; };
            let acceptor = acceptor.clone(); let replies = replies.clone(); let seen = seen.clone(); let gate = gate.clone(); let stop = stop.clone();
            let rate_limits = rate_limits.clone();
            let data = data.clone(); let base = base.clone();
            let actions = actions.clone();
            let variables = variables.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(socket).await else { return; };
                let mut bytes = Vec::new(); let mut buffer = [0; 4096];
                loop {
                    let n = stream.read(&mut buffer).await.unwrap_or(0);
                    if n == 0 || bytes.len() > 64 * 1024 { return; }
                    bytes.extend_from_slice(&buffer[..n]);
                    if bytes.windows(4).any(|w| w == b"\r\n\r\n") { break; }
                }
                let header_end = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
                let mut line = headers.lines().next().unwrap_or_default().split_ascii_whitespace();
                let method = line.next().unwrap_or_default();
                let target = line.next().unwrap_or_default().to_string();
                if method == "GET" && data.serve(&mut stream, &target, &headers, provider, &base).await {
                    // TLS write_all may leave ciphertext buffered when the socket is not
                    // writable (notably on Windows). Flush it and send close_notify before
                    // dropping the connection, just like the JSON response paths below.
                    let _ = stream.shutdown().await;
                    return;
                }
                let credential = headers.lines().filter_map(|h| h.split_once(':')).find(|(k,_)| k.eq_ignore_ascii_case("authorization")).and_then(|(_,v)| v.trim().strip_prefix("Bearer "));
                let second_actor = credential == Some(TOKEN_B);
                if !second_actor && credential != Some(TOKEN) { let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await; return; }
                if method != "GET" {
                    if method == "DELETE" && !second_actor && caches::delete(provider, target.as_str(), &actions, &replies) {
                        seen.lock().push(format!("DELETE {target}"));
                        if actions.drop_response.swap(false, std::sync::atomic::Ordering::SeqCst) { return; }
                        let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        let _ = stream.shutdown().await;
                        return;
                    }
                    if !matches!(method,"POST"|"PUT"|"DELETE") || second_actor { return; }
                    let length = headers.lines().filter_map(|h| h.split_once(':')).find(|(k,_)| k.eq_ignore_ascii_case("content-length")).and_then(|(_,v)| v.trim().parse::<usize>().ok()).unwrap_or(0);
                    if length > 256 * 1024 { return; }
                    while bytes.len() < header_end + length {
                        let n = stream.read(&mut buffer).await.unwrap_or(0);
                        if n == 0 || bytes.len() + n > header_end + 256 * 1024 { return; }
                        bytes.extend_from_slice(&buffer[..n]);
                    }
                    seen.lock().push(format!("{method} {target}"));
                    let path = url::Url::parse(&format!("https://fixture.invalid{target}")).unwrap();
                    let payload: Value = serde_json::from_slice(&bytes[header_end..header_end+length]).unwrap_or(Value::Null);
                    // Read-only GraphQL fixtures are separate from mutation dispatch.
                    let graphql_read = payload["query"].as_str().and_then(|query| {
                        let key = if query.starts_with("query NoliWorkItems(") { "work-items-list" }
                            else if query.starts_with("query NoliWorkItem(") { "work-items-read" } else { return None; };
                        replies.lock().get(key).cloned()
                    });
                    let reply = graphql_read.or_else(|| variables.apply(provider,method,path.path(),&bytes[header_end..header_end+length],&replies))
                        .or_else(|| actions.apply(provider,method,path.path(),&bytes[header_end..header_end+length],&base,&replies))
                        .or_else(|| {
                            // Explicit fixture rows support merge inspection and its one send.
                            let query=serde_json::from_slice::<Value>(&bytes[header_end..header_end+length]).ok();
                            let key=if path.path()=="/api/graphql" && query.as_ref().is_some_and(|v|v["query"].as_str().is_some_and(|q|q.starts_with("query"))) {path.path().into()}else{format!("{method} {}",path.path())};
                            replies.lock().get(&key).cloned()
                        });
                    let Some(reply) = reply else { let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await; return; };
                    if actions.drop_response.swap(false,std::sync::atomic::Ordering::SeqCst) || variables.drop_response.swap(false,std::sync::atomic::Ordering::SeqCst) { return; }
                    let body = if reply.status == 204 { Vec::new() } else { serde_json::to_vec(&reply.body).unwrap() };
                    let head = format!("HTTP/1.1 {} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",reply.status,body.len());
                    let _ = stream.write_all(head.as_bytes()).await; let _ = stream.write_all(&body).await; let _ = stream.shutdown().await;
                    return;
                }
                let url = url::Url::parse(&format!("https://fixture.invalid{target}")).unwrap();
                let mut key = url.path().to_owned();
                for (name, value) in url.query_pairs() { if name == "include_retried" || name == "source" { key.push_str(&format!("?{name}={value}")); } }
                seen.lock().push(target.clone());
                let page = url.query_pairs().find(|(name,_)| name == "page").map(|(_,value)| value.into_owned()).unwrap_or_else(|| "1".into());
                let paged = format!("{key}{}page={page}",if key.contains('?') {"&"} else {"?"});
                let mut reply = {let replies=replies.lock();replies.get(&paged).or_else(||replies.get(&key)).cloned().unwrap_or(Reply { status:404,body:json!({"message":"Unknown fixture endpoint"}),link:None })};
                if second_actor && url.path().ends_with("/user") { reply.body["id"] = json!(20); reply.body["login"] = json!("ci-second"); reply.body["username"] = json!("ci-second"); }
                if second_actor && url.path().ends_with("/personal_access_tokens/self") { reply.body["id"] = json!(9); reply.body["user_id"] = json!(20); }
                let pause = { let mut slot = gate.lock(); if slot.as_ref().is_some_and(|g| url.path().ends_with(&g.suffix)) { slot.take() } else { None } };
                if let Some(pause) = pause { pause.entered.notify_one(); tokio::select! { _ = pause.release.notified() => {}, _ = stop.cancelled() => return } }
                let body = serde_json::to_vec(&reply.body).unwrap();
                let link = reply.link.map(|v| format!("Link: {v}\r\n")).unwrap_or_default();
                let rate_limit = rate_limits.lock().get(&key).map(|rate|format!("RateLimit-Remaining: {}\r\nRateLimit-Limit: {}\r\nRateLimit-Reset: {}\r\n",rate.remaining,rate.limit,rate.reset)).unwrap_or_default();
                let head = format!("HTTP/1.1 {} Fixture\r\nContent-Type: application/json\r\nX-OAuth-Scopes: repo\r\n{link}{rate_limit}Content-Length: {}\r\nConnection: close\r\n\r\n",reply.status,body.len());
                let _ = stream.write_all(head.as_bytes()).await; let _ = stream.write_all(&body).await; let _ = stream.shutdown().await;
            });
        }});
        Ok(fixture)
    }
    pub fn set(&self, path: &str, body: Value) { self.replies.lock().insert(path.into(),Reply { status:200,body,link:None }); }
    pub fn large_jobs(&self) -> Result<()> {
        let github=self.origin.provider==ForgeKind::Github;
        let path=if github {"/api/v3/repos/group/repo/actions/runs/501/attempts/2/jobs"} else {"/api/v4/projects/71/pipelines/501/jobs"};
        let key=format!("{path}{}",if github {""} else {"?include_retried=false"});
        let original=self.replies.lock().get(&key).ok_or("Missing native jobs seed")?.body.clone();
        let seed=if github {original["jobs"].as_array()} else {original.as_array()}.ok_or("Native jobs seed is not a collection")?;
        let template=seed.first().ok_or("Native jobs seed is empty")?;
        let mut jobs=seed.clone();
        for index in jobs.len()..200 {
            let id=10_000+index;
            let mut job=template.clone();
            job["id"]=json!(id);job["name"]=json!(format!("Native CI matrix shard {:03}",index+1));
            job[if github {"html_url"} else {"web_url"}]=json!(format!("{}/group/repo/{}",self.origin.web_base,if github {format!("actions/runs/501/job/{id}")} else {format!("-/jobs/{id}")}));
            jobs.push(job);
        }
        let mut replies=self.replies.lock();
        for retried in if github {vec![None]} else {vec![Some(false),Some(true)]} {
            let filters=retried.map(|value|format!("include_retried={value}&")).unwrap_or_default();
            for (index,page) in jobs.chunks(50).enumerate() {
                let number=index+1;
                let link=(number<4).then(||format!("<{}{path}?{filters}per_page=50&page={}>; rel=\"next\"",self.origin.web_base,number+1));
                let body=if github {json!({"jobs":page,"total_count":200})} else {json!(page)};
                replies.insert(format!("{path}?{filters}page={number}"),Reply {status:200,body,link});
            }
        }
        Ok(())
    }
    pub fn pause(&self, suffix: &str) -> Arc<ReadGate> {
        let value = Arc::new(ReadGate { suffix:suffix.into(),entered:Notify::new(),release:Notify::new() });
        assert!(self.gate.lock().replace(value.clone()).is_none()); value
    }
    pub fn context(&self) -> ForgeCacheContext {
        ForgeCacheContext { repository:ForgeRepositoryRef { origin:self.origin.id.clone(), id:if self.origin.provider == ForgeKind::Github { StableRepositoryId::Github { repository_id:"71".into(),node_id:"repo-node".into() } } else { StableRepositoryId::Gitlab { project_id:"71".into() } } },account:ForgeAccountId("0199d3a0-0000-7000-8000-000000000180".into()),authorization_generation:1,binding_generation:Some(1),origin_revision:1,ca_policy:self.origin.ca_policy.clone() }
    }
    pub fn run_handle(&self) -> ForgeResourceHandle {
        let ctx = self.context(); let github = self.origin.provider == ForgeKind::Github;
        ForgeResourceHandle { origin:ctx.repository.origin,account:ctx.account,repository:ctx.repository.id,kind:ForgeResourceKind::Pipeline,resource:if github { ForgeResourceId::Github{id:"501".into(),node_id:None,number:None} } else { ForgeResourceId::Gitlab{id:"501".into(),number:None} },web_url:format!("{}/group/repo/{}501",self.origin.web_base,if github {"actions/runs/"} else {"-/pipelines/"}) }
    }
    pub fn review_handle(&self) -> ForgeResourceHandle {
        let mut h = self.run_handle(); h.kind = ForgeResourceKind::Review;
        h.resource = if self.origin.provider == ForgeKind::Github { ForgeResourceId::Github{id:"170".into(),node_id:Some("review-node".into()),number:Some("17".into())} } else { ForgeResourceId::Gitlab{id:"170".into(),number:Some("17".into())} };
        h.web_url = format!("{}/group/repo/{}17",self.origin.web_base,if self.origin.provider == ForgeKind::Github {"pull/"} else {"-/merge_requests/"}); h
    }
    pub fn gitlab_synthetic_pipeline(&self, sha: &str, git_ref: &str) {
        assert_eq!(self.origin.provider,ForgeKind::Gitlab);
        let root = "/api/v4/projects/71";
        let mut replies = self.replies.lock();
        let mut pipeline = replies.get(&format!("{root}/pipelines/501")).unwrap().body.clone();
        pipeline["sha"] = json!(sha); pipeline["ref"] = json!(git_ref); pipeline["status"] = json!("success");
        replies.get_mut(&format!("{root}/pipelines")).unwrap().body = json!([pipeline.clone()]);
        replies.get_mut(&format!("{root}/pipelines/501")).unwrap().body = pipeline.clone();
        replies.get_mut(&format!("{root}/merge_requests/17")).unwrap().body["head_pipeline"] = pipeline;
        for suffix in ["jobs?include_retried=false","jobs?include_retried=true","bridges"] {
            for job in replies.get_mut(&format!("{root}/pipelines/501/{suffix}")).unwrap().body.as_array_mut().unwrap() {
                job["pipeline"]["sha"] = json!(sha); job["status"] = json!("success");
                if let Some(downstream) = job.get_mut("downstream_pipeline") { downstream["sha"] = json!(sha); }
            }
        }
        let mut statuses = replies.get(&format!("{root}/repository/commits/{SHA}/statuses")).unwrap().body.clone();
        for status in statuses.as_array_mut().unwrap() { status["sha"] = json!(sha); status["status"] = json!("success"); }
        replies.insert(format!("{root}/repository/commits/{sha}/statuses"),Reply {status:200,body:statuses,link:None});
        replies.get_mut(&format!("{root}/merge_requests/17/status_checks")).unwrap().body[0]["status"] = json!("passed");
    }
    pub fn client(&self) -> Result<ForgeClient> {
        let transport = NativeTransport::new(TransportConfig { requests_per_window:10_000,..Default::default() })?;
        Ok(transport.client(self.origin.clone(),Some(CaTrust::from_pem(self.pem.as_bytes())?),ActorContext::Account{id:self.context().account,credential:BearerCredential::new(TOKEN)?})?)
    }
    fn seed(&self) {
        let base = &self.origin.web_base;
        let github = self.origin.provider == ForgeKind::Github;
        let api = if github {"/api/v3"} else {"/api/v4"};
        let root = if github {"/api/v3/repos/group/repo"} else {"/api/v4/projects/71"};
        self.set(&format!("{api}/user"),if github {json!({"id":19,"login":"ci-actor"})} else {json!({"id":19,"username":"ci-actor"})});
        self.set(&format!("{api}/personal_access_tokens/self"),json!({"id":8,"user_id":19,"scopes":["read_api"],"active":true,"revoked":false,"expires_at":null}));
        let repository = if github {json!({"id":71,"node_id":"repo-node","full_name":"group/repo","html_url":format!("{base}/group/repo"),"default_branch":"main"})} else {json!({"id":71,"path_with_namespace":"group/repo","web_url":format!("{base}/group/repo"),"default_branch":"main","only_allow_merge_if_pipeline_succeeds":true})};
        self.set(root,repository.clone());
        self.set(&format!("{api}/{}",if github {"repositories/71"} else {"projects/group%2Frepo"}),repository);
        if github {
            let run = json!({"id":501,"name":"Build and deploy","repository":{"id":71},"head_sha":SHA,"head_branch":"topic","event":"pull_request","status":"completed","conclusion":"success","run_attempt":2,"check_suite_id":701,"html_url":format!("{base}/group/repo/actions/runs/501"),"created_at":"2026-10-12T10:00:00Z","updated_at":"2026-10-12T11:00:00Z","referenced_workflows":[{"path":"group/repo/.github/workflows/reusable.yml@main","sha":SHA,"ref":"refs/heads/main"}]});
            self.set(&format!("{root}/actions/runs"),json!({"workflow_runs":[run.clone()]}));
            self.set(&format!("{root}/actions/runs/501"),run.clone());
            let mut older = run; older["run_attempt"] = json!(1); older["conclusion"] = json!("cancelled");
            self.set(&format!("{root}/actions/runs/501/attempts/1"),older);
            for attempt in 1..=2 { self.set(&format!("{root}/actions/runs/501/attempts/{attempt}/jobs"),json!({"jobs":[{"id":800+attempt,"run_id":501,"run_attempt":attempt,"head_sha":SHA,"name":"Test <untrusted>","status":"completed","conclusion":if attempt==1 {"cancelled"} else {"success"},"html_url":format!("{base}/group/repo/actions/runs/501/job/{}",800+attempt),"steps":[{"number":1,"name":"Compile","status":"completed","conclusion":"success"},{"number":2,"name":"Deploy approval","status":"waiting","conclusion":null}]}]})); }
            self.set(&format!("{root}/commits/{SHA}/check-suites"),json!({"check_suites":[{"id":701,"head_sha":SHA,"status":"completed","conclusion":"success","app":{"id":42,"name":"GitHub Actions"}}]}));
            self.set(&format!("{root}/commits/{SHA}/check-runs"),json!({"check_runs":[{"id":802,"name":"Test","head_sha":SHA,"status":"completed","conclusion":"success","check_suite":{"id":701},"app":{"id":42,"slug":"github-actions"},"html_url":format!("{base}/group/repo/actions/runs/501/job/802")}]}));
            self.set(&format!("{root}/commits/{SHA}/statuses"),json!([{"id":901,"context":"External security","state":"success","target_url":"https://security.invalid/report"},{"id":900,"context":"External security","state":"failure"}]));
            for branch in ["main","topic"] {
                self.set(&format!("{root}/branches/{branch}/protection/required_status_checks"),json!({"checks":[{"context":"External security","app_id":null}]}));
                self.set(&format!("{root}/rules/branches/{branch}"),json!([]));
            }
            self.set(&format!("{root}/pulls/17"),json!({"id":170,"node_id":"review-node","number":17,"html_url":format!("{base}/group/repo/pull/17"),"title":"CI fixture","body":null,"user":null,"state":"open","draft":false,"head":{"ref":"topic","sha":SHA,"repo":{"id":71,"node_id":"repo-node"}},"base":{"ref":"main","sha":SHA,"repo":{"id":71,"node_id":"repo-node"}},"merged":false,"merge_commit_sha":null,"mergeable":true,"auto_merge":null,"created_at":"2026-10-12T10:00:00Z","updated_at":"2026-10-12T11:00:00Z","merged_at":null,"closed_at":null}));
        } else {
            let run = json!({"id":501,"project_id":71,"name":"Deploy","sha":SHA,"ref":"topic","source":"merge_request_event","status":"manual","web_url":format!("{base}/group/repo/-/pipelines/501"),"created_at":"2026-10-12T10:00:00Z","updated_at":"2026-10-12T11:00:00Z"});
            self.set(&format!("{root}/pipelines"),json!([run.clone()])); self.set(&format!("{root}/pipelines?source=parent_pipeline"),json!([])); self.set(&format!("{root}/pipelines/501"),run.clone());
            let job = |id, name, stage, status, allowed| json!({"id":id,"name":name,"stage":stage,"status":status,"allow_failure":allowed,"pipeline":{"id":501,"sha":SHA},"web_url":format!("{base}/group/repo/-/jobs/{id}")});
            let current = vec![job(802,"Deploy","deploy","manual",false),job(803,"Optional scan","test","failed",true),job(804,"Cancelled job","test","canceled",false)];
            self.set(&format!("{root}/pipelines/501/jobs?include_retried=false"),json!(current));
            let mut all = current; all.push(job(801,"Deploy","deploy","success",false)); self.set(&format!("{root}/pipelines/501/jobs?include_retried=true"),json!(all));
            let mut bridge = job(810,"Child tests","test","pending",false); bridge["downstream_pipeline"] = json!({"id":502,"project_id":71,"sha":SHA,"ref":"topic","status":"pending","web_url":format!("{base}/group/repo/-/pipelines/502")});
            let mut cross = job(811,"Cross-project deploy","deploy","manual",false); cross["downstream_pipeline"] = json!({"id":601,"project_id":99,"sha":SHA,"ref":"release","status":"blocked","web_url":format!("{base}/other/project/-/pipelines/601")});
            let mut unknown = job(812,"Old deployment child","test","canceled",true); unknown["downstream_pipeline"] = json!({"id":602,"sha":SHA,"ref":"topic","status":"canceled","web_url":"https://untrusted.invalid/pipelines/602"});
            self.set(&format!("{root}/pipelines/501/bridges"),json!([bridge,cross,unknown]));
            self.set(&format!("{root}/repository/commits/{SHA}/statuses"),json!([{"id":803,"name":"Optional scan","sha":SHA,"status":"failed"},{"id":901,"name":"External security","sha":SHA,"status":"success"}]));
            self.set(&format!("{root}/merge_requests/17/status_checks"),json!([{"id":902,"name":"Compliance approval","status":"pending","external_url":"https://external.invalid/approve"}]));
            self.set(&format!("{root}/merge_requests/17"),json!({"id":170,"iid":17,"target_project_id":71,"source_project_id":71,"web_url":format!("{base}/group/repo/-/merge_requests/17"),"title":"CI fixture","description":null,"author":{"id":19,"username":"ci-actor","name":null},"source_branch":"topic","target_branch":"main","sha":SHA,"draft":false,"state":"opened","detailed_merge_status":"ci_must_pass","merge_commit_sha":null,"squash_commit_sha":null,"blocking_discussions_resolved":true,"should_remove_source_branch":false,"merge_when_pipeline_succeeds":false,"head_pipeline":run,"created_at":"2026-10-12T10:00:00Z","updated_at":"2026-10-12T11:00:00Z","merged_at":null,"closed_at":null}));
        }
    }
}

#[tokio::test]
async fn native_github_attempts_and_external_requirements() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; let client = fixture.client()?;
    let mut request = ForgeCiRequest { selection:ForgeCiSelection { review:Some(fixture.review_handle()),run:Some(fixture.run_handle()),attempt:Some(1),..Default::default() },include_retried:false,offline:false };
    let older = forge_ci::read(&client,&fixture.context(),&request,&CancellationToken::new()).await?;
    let run = older.selected_run.as_ref().unwrap(); assert_eq!((run.attempt,run.latest_attempt),(Some(1),Some(2)));
    assert_eq!(run.conclusion.as_deref(),Some("cancelled")); assert_eq!(older.jobs[0].attempt,Some(1)); assert_eq!(older.jobs[0].steps[1].status,"waiting");
    assert_eq!(run.referenced_workflows[0].path,"group/repo/.github/workflows/reusable.yml@main");
    assert_eq!(run.referenced_workflows[0].sha,SHA);
    assert_eq!(older.summary,Some(ChecksState::Pending));
    assert!(older.checks.iter().any(|c| c.name=="External security" && c.ci_job==Some(false) && c.required==Some(true)));
    assert_eq!(older.checks.iter().filter(|c| c.name=="External security").count(),1);
    request.selection.attempt = None;
    let latest = forge_ci::read(&client,&fixture.context(),&request,&CancellationToken::new()).await?;
    assert_eq!(latest.selected_run.as_ref().unwrap().attempt,Some(2)); assert_eq!(latest.summary,Some(ChecksState::Passing));
    fixture.replies.lock().get_mut("/api/v3/repos/group/repo/actions/runs/501/attempts/2/jobs").unwrap().body["jobs"][0]["run_attempt"] = json!(1);
    assert!(forge_ci::read(&client,&fixture.context(),&request,&CancellationToken::new()).await.is_err());
    println!("CI_NATIVE_GITHUB_ATTEMPTS_REQUIRED_OK"); Ok(())
}
#[tokio::test]
async fn native_gitlab_retries_bridges_and_blocking_states() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Gitlab).await?; let client = fixture.client()?;
    let mut request = ForgeCiRequest { selection:ForgeCiSelection { review:Some(fixture.review_handle()),..Default::default() },include_retried:false,offline:false };
    let current = forge_ci::read(&client,&fixture.context(),&request,&CancellationToken::new()).await?;
    assert_eq!(current.jobs.len(),3); assert!(current.jobs.iter().all(|j| !j.retried));
    request.include_retried = true;
    let history = forge_ci::read(&client,&fixture.context(),&request,&CancellationToken::new()).await?;
    assert_eq!(history.jobs.len(),4); assert_eq!(history.jobs.iter().filter(|j| j.retried).count(),1);
    assert!(history.jobs.iter().any(|j| j.status=="manual" && !j.allow_failure));
    assert!(history.jobs.iter().any(|j| j.status=="failed" && j.allow_failure));
    assert!(history.jobs.iter().any(|j| j.status=="canceled"));
    assert_eq!(history.bridges.len(),3); assert_eq!(history.bridges[1].downstream.as_ref().unwrap().status,"blocked");
    assert!(history.bridges[2].downstream.as_ref().unwrap().handle.is_none());
    assert!(history.checks.iter().any(|c| c.kind==ForgeCiCheckKind::ExternalStatus && c.required==Some(true) && c.ci_job==Some(false)));
    assert_ne!(history.summary,Some(ChecksState::Passing));
    assert!(!fixture.seen.lock().iter().any(|p| p.contains("projects/99") || p.contains("pipelines/502")));
    println!("CI_NATIVE_GITLAB_RETRIES_CHILDREN_MANUAL_OK"); Ok(())
}
#[tokio::test]
async fn native_unknown_rules_and_cancelled_reads_never_pass() -> Result<()> {
    let fixture = Fixture::start(ForgeKind::Github).await?; let client = fixture.client()?;
    fixture.replies.lock().get_mut("/api/v3/repos/group/repo/rules/branches/main").unwrap().status=403;
    let request = ForgeCiRequest { selection:ForgeCiSelection { review:Some(fixture.review_handle()),..Default::default() },include_retried:false,offline:false };
    let observed = forge_ci::read(&client,&fixture.context(),&request,&CancellationToken::new()).await?;
    assert!(!observed.requirements.complete); assert_eq!(observed.summary,Some(ChecksState::Pending));
    let cancel = CancellationToken::new(); cancel.cancel(); assert!(forge_ci::read(&client,&fixture.context(),&request,&cancel).await.is_err());
    println!("CI_NATIVE_UNKNOWN_CANCELLED_OK"); Ok(())
}

#[tokio::test]
async fn native_gitlab_external_checks_keep_source_head_for_synthetic_pipelines() -> Result<()> {
    for (synthetic,git_ref) in SYNTHETIC_CASES {
        let fixture = Fixture::start(ForgeKind::Gitlab).await?;
        fixture.gitlab_synthetic_pipeline(synthetic,git_ref);
        let request = ForgeCiRequest { selection:ForgeCiSelection { review:Some(fixture.review_handle()),run:Some(fixture.run_handle()),sha:Some(synthetic.into()),git_ref:Some(git_ref.into()),..Default::default() },include_retried:false,offline:false };
        let client = fixture.client()?;
        let observed = forge_ci::read(&client,&fixture.context(),&request,&CancellationToken::new()).await?;
        assert_eq!(observed.review_head_sha.as_deref(),Some(SHA));
        assert_eq!(observed.selection.sha.as_deref(),Some(synthetic));
        assert_eq!(observed.selected_run.as_ref().unwrap().sha,synthetic);
        assert_eq!(observed.selected_run.as_ref().unwrap().git_ref,git_ref);
        assert!(observed.checks.iter().any(|check| check.kind==ForgeCiCheckKind::ExternalStatus && check.sha==SHA));
        assert!(observed.checks.iter().any(|check| check.kind==ForgeCiCheckKind::CommitStatus && check.sha==synthetic));
        assert!(observed.checks.iter().all(|check| check.sha==if check.kind==ForgeCiCheckKind::ExternalStatus {SHA} else {synthetic}));
        assert_eq!(observed.summary,Some(ChecksState::Passing));
        fixture.replies.lock().get_mut("/api/v4/projects/71/merge_requests/17").unwrap().body["sha"] = Value::Null;
        let error = forge_ci::read(&client,&fixture.context(),&request,&CancellationToken::new()).await.unwrap_err();
        assert!(matches!(error,noli_forge::ForgeError::Input(_)));
    }
    println!("CI_NATIVE_GITLAB_EXTERNAL_SOURCE_HEAD_OK"); Ok(())
}

#[tokio::test]
async fn native_gitlab_review_watch_synthetic_checks_keep_source_head() -> Result<()> {
    for (synthetic, git_ref) in SYNTHETIC_CASES {
        let fixture = Fixture::start(ForgeKind::Gitlab).await?;
        fixture.gitlab_synthetic_pipeline(synthetic, git_ref);
        let client = fixture.client()?;
        let context = fixture.context();
        let handle = fixture.review_handle();
        let cancel = CancellationToken::new();
        let initial = noli_forge::review_watch::read(&client, &context, &handle, &[ReviewWatchClass::Checks], &[], &cancel).await?;
        assert!(!initial.terminal);
        assert!(initial.facts.iter().all(|fact| !fact.actionable));
        fixture.replies.lock().get_mut("/api/v4/projects/71/pipelines/501/jobs?include_retried=false").unwrap().body[0]["status"] = json!("failed");
        let failed = noli_forge::review_watch::read(&client, &context, &handle, &[ReviewWatchClass::Checks], &[], &cancel).await?;
        let actionable = failed.facts.iter().filter(|fact| fact.actionable).collect::<Vec<_>>();
        assert_eq!(actionable.len(), 1);
        assert_eq!(actionable[0].class, EventClass::CiState);
        assert_eq!(actionable[0].role, AuthorRole::System);
        let previous = initial.facts.iter().find(|fact| fact.key == actionable[0].key).unwrap();
        assert_ne!(previous.digest, actionable[0].digest);
        let repeated = noli_forge::review_watch::read(&client, &context, &handle, &[ReviewWatchClass::Checks], &[], &cancel).await?;
        assert_eq!(failed, repeated);
    }
    println!("CI_NATIVE_GITLAB_REVIEW_WATCH_SYNTHETIC_OK");
    Ok(())
}

#[tokio::test]
async fn native_large_jobs_keep_four_bounded_pages() -> Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=Fixture::start(provider).await?;fixture.large_jobs()?;
        let observed=forge_ci::read(&fixture.client()?,&fixture.context(),&ForgeCiRequest {selection:ForgeCiSelection {review:Some(fixture.review_handle()),..Default::default()},include_retried:false,offline:false},&CancellationToken::new()).await?;
        assert!(observed.complete,"{provider:?}: {:?}",observed.limitations);
        assert_eq!(observed.jobs.len(),200);
        let ids=observed.jobs.iter().map(|job| match &job.handle.resource {ForgeResourceId::Github {id,..}|ForgeResourceId::Gitlab {id,..}=>id.clone(),_=>panic!("Native job ID missing")}).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids.len(),200);
        let seen=fixture.seen.lock();
        let pages=seen.iter().filter_map(|target|url::Url::parse(&format!("https://fixture.invalid{target}")).ok()).filter(|uri|uri.path().ends_with("/jobs")).filter_map(|uri|uri.query_pairs().find(|(name,_)|name=="page").and_then(|(_,value)|value.parse::<u32>().ok())).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(pages,std::collections::BTreeSet::from([1,2,3,4]),"{provider:?}: only the four native jobs pages may be fetched");
    }
    Ok(())
}

#[tokio::test]
async fn native_watch_terminal_provider_fixtures()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=Fixture::start(provider).await?;
        let path=if provider==ForgeKind::Github {"/api/v3/repos/group/repo/pulls/17"}else{"/api/v4/projects/71/merge_requests/17"};
        for merged in [false,true] {
            {let mut replies=fixture.replies.lock();let review=&mut replies.get_mut(path).unwrap().body;review["state"]=json!(if merged && provider==ForgeKind::Gitlab {"merged"}else{"closed"});review["merged"]=json!(merged);}
            let observation=noli_forge::review_watch::read_native(&fixture.client()?,&fixture.context(),&fixture.review_handle(),None,true,0,&CancellationToken::new()).await?;
            assert_eq!(observation.merged,merged);
            assert_eq!(observation.closed,!merged);
            assert!(!observation.checks_digest.is_empty(),"terminal observations must satisfy Core's bounded digest contract");
            assert_eq!(observation.events.len(),1);
            assert!(observation.events[0].needs_action);
            assert_eq!(observation.events[0].summary,if merged {"merged"}else{"closed without merging"});
        }
    }
    Ok(())
}

#[tokio::test]
async fn native_exact_head_ci_accepts_review_ref_aliases() -> Result<()> {
    for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
        let fixture = Fixture::start(provider).await?;
        if provider == ForgeKind::Gitlab {
            fixture.gitlab_synthetic_pipeline(SHA, "refs/merge-requests/17/head");
        }
        for git_ref in [None, Some(if provider == ForgeKind::Gitlab { "refs/merge-requests/17/head" } else { "refs/pull/17/head" })] {
            let request = ForgeCiRequest { selection: ForgeCiSelection { review: Some(fixture.review_handle()), sha: Some(SHA.into()), git_ref: git_ref.map(Into::into), ..Default::default() }, include_retried: false, offline: false };
            let observed = forge_ci::read(&fixture.client()?, &fixture.context(), &request, &CancellationToken::new()).await?;
            assert_eq!(observed.selected_run.as_ref().unwrap().sha, SHA);
            if provider == ForgeKind::Github { assert_eq!(observed.suites[0].sha, SHA); }
            let seen = fixture.seen.lock();
            assert!(seen.iter().filter(|path| path.contains("/actions/runs?") || path.contains("/pipelines?")).all(|path| !path.contains("branch=") && !path.contains("ref=")));
        }
        let git_ref = if provider == ForgeKind::Gitlab { "refs/merge-requests/17/head" } else { "refs/pull/17/head" };
        let encoded = percent_encoding::utf8_percent_encode(git_ref, percent_encoding::NON_ALPHANUMERIC);
        fixture.set(&if provider == ForgeKind::Gitlab { format!("/api/v4/projects/71/repository/commits/{encoded}") } else { format!("/api/v3/repos/group/repo/commits/{encoded}") },
            if provider == ForgeKind::Gitlab { json!({"id":SHA}) } else { json!({"sha":SHA}) });
        let request = ForgeCiRequest { selection: ForgeCiSelection { git_ref:Some(git_ref.into()), ..Default::default() },include_retried:false,offline:false };
        let observed = forge_ci::read(&fixture.client()?, &fixture.context(), &request, &CancellationToken::new()).await?;
        assert_eq!(observed.selected_run.as_ref().unwrap().sha, SHA);
        if provider == ForgeKind::Github { assert_eq!(observed.suites[0].sha, SHA); }
    }
    Ok(())
}

fn individual(id: u64, author: &str, body: &str, system: bool) -> Value {
    json!({"id":format!("d{id}"),"individual_note":true,"notes":[{"id":id,"author":{"username":author},"body":body,"system":system}]})
}
fn diff_thread(id: &str, note: u64, author: &str, resolved: bool) -> Value {
    json!({"id":id,"individual_note":false,"notes":[{"id":note,"type":"DiffNote","author":{"username":author},"body":"review","system":false,"resolvable":true,"resolved":resolved,"position":{"new_path":"src/a.rs","new_line":4}}]})
}
fn summaries(observation: &noli_forge::review_watch::NativeReviewObservation) -> Vec<String> { observation.events.iter().map(|e| e.summary.clone()).collect() }

#[tokio::test]
async fn native_gitlab_watch_conversation_merge_and_resolution_fixtures()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Gitlab).await?;
    let root="/api/v4/projects/71";
    let review=format!("{root}/merge_requests/17");
    fixture.set(&format!("{review}/discussions"),json!([]));
    fixture.set(&format!("{root}/repository/branches/main"),json!({"commit":{"id":SHA}}));
    let client=fixture.client()?;let context=fixture.context();let handle=fixture.review_handle();let cancel=CancellationToken::new();
    let baseline=noli_forge::review_watch::read_native(&client,&context,&handle,None,true,0,&cancel).await?;
    // Every note is a discussion; individual notes are top-level comments.
    let mut discussions:Vec<_>=[("ci-actor",1),("vercel",2),("reviewer",3),("github-actions",4)].into_iter().map(|(author,id)|individual(id,author,"human comment",false)).collect();
    let mut thread=diff_thread("discussion",10,"reviewer",false);
    thread["notes"].as_array_mut().unwrap().push(json!({"id":11,"type":"DiffNote","author":{"username":"other"},"body":"reply","system":false}));
    discussions.push(thread);
    fixture.set(&format!("{review}/discussions"),json!(discussions));
    {let mut replies=fixture.replies.lock();let value=&mut replies.get_mut(&review).unwrap().body;value["detailed_merge_status"]=json!("need_rebase");value["has_conflicts"]=json!(true);}
    let changed=noli_forge::review_watch::read_native(&client,&context,&handle,Some(&baseline.cursor),true,0,&cancel).await?;
    let reported=summaries(&changed);
    assert!(reported.iter().any(|s|s.contains("comment from reviewer")));
    assert!(!reported.iter().any(|s|s.contains("ci-actor")||s.contains("vercel")||s.contains("github-actions")));
    for expected in ["new thread from reviewer","thread reply from other","BEHIND","DIRTY","unresolved"] {assert!(reported.iter().any(|s|s.contains(expected)),"{expected}: {reported:?}");}
    assert!(changed.behind && changed.dirty);assert_eq!(changed.unresolved_threads,1);
    {let mut replies=fixture.replies.lock();replies.get_mut(&format!("{review}/discussions")).unwrap().body[4]["notes"][0]["resolved"]=json!(true);}
    let resolved=noli_forge::review_watch::read_native(&client,&context,&handle,Some(&changed.cursor),true,0,&cancel).await?;
    assert_eq!(resolved.unresolved_threads,0);
    assert!(resolved.events.iter().any(|e|e.summary=="review thread resolved"));
    assert!(!resolved.events.iter().any(|e|e.summary.starts_with("comment from")),"unchanged and edited comments must not replay");
    Ok(())
}

#[tokio::test]
async fn native_watch_blockers_fire_once_per_head_and_threads_only_when_rising()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Gitlab).await?;
    let root="/api/v4/projects/71";
    let review=format!("{root}/merge_requests/17");let path=format!("{review}/discussions");
    fixture.set(&format!("{root}/repository/branches/main"),json!({"commit":{"id":SHA}}));
    fixture.set(&path,json!([diff_thread("t1",21,"reviewer",false),diff_thread("t2",22,"reviewer",false)]));
    let status=|value:&str|{fixture.replies.lock().get_mut(&review).unwrap().body["detailed_merge_status"]=json!(value);};
    status("need_rebase");
    let client=fixture.client()?;let context=fixture.context();let handle=fixture.review_handle();let cancel=CancellationToken::new();
    let read=|previous:Option<Value>,ready:bool|{let (client,context,handle,cancel)=(&client,&context,&handle,&cancel);async move {noli_forge::review_watch::read_native(client,context,handle,previous.as_ref(),ready,0,cancel).await}};
    // Not waiting for ready: state present when armed is the baseline, never needs action.
    let other=read(None,false).await?;
    assert!(other.events.is_empty(),"{:?}",summaries(&other));
    // Waiting for ready: blockers present when armed need action once.
    let armed=read(None,true).await?;
    let blocked=summaries(&armed);
    assert!(blocked.contains(&"merge state is BEHIND".to_owned()) && blocked.iter().any(|s|s.starts_with("blocked by 2 unresolved threads")),"{blocked:?}");
    assert!(armed.events.iter().all(|e|e.needs_action));
    // BEHIND flaps through a recalculation: no second wake on the same head.
    status("checking");
    let checking=read(Some(armed.cursor),true).await?;
    assert!(checking.events.is_empty() && !checking.behind,"{:?}",summaries(&checking));
    status("need_rebase");
    let again=read(Some(checking.cursor),true).await?;
    assert!(again.behind && again.events.is_empty(),"{:?}",summaries(&again));
    // Resolving threads one at a time wakes nothing beyond the resolution notices.
    status("mergeable");
    fixture.replies.lock().get_mut(&path).unwrap().body[0]["notes"][0]["resolved"]=json!(true);
    let one=read(Some(again.cursor),true).await?;
    assert_eq!(one.unresolved_threads,1);
    assert!(one.events.iter().all(|e|!e.needs_action && e.summary=="review thread resolved"),"{:?}",summaries(&one));
    fixture.replies.lock().get_mut(&path).unwrap().body[1]["notes"][0]["resolved"]=json!(true);
    let none=read(Some(one.cursor),true).await?;
    assert_eq!(none.unresolved_threads,0);
    assert!(none.events.iter().all(|e|!e.needs_action),"{:?}",summaries(&none));
    // A new unresolved thread raises the count: it blocks ready again.
    fixture.replies.lock().get_mut(&path).unwrap().body.as_array_mut().unwrap().push(diff_thread("t3",23,"reviewer",false));
    let rose=read(Some(none.cursor),true).await?;
    assert!(rose.events.iter().any(|e|e.needs_action && e.summary.starts_with("blocked by 1 unresolved threads")),"{:?}",summaries(&rose));
    Ok(())
}

#[tokio::test]
async fn native_gitlab_deleted_discussions_leave_the_unresolved_count()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Gitlab).await?;
    let root="/api/v4/projects/71";
    let path=format!("{root}/merge_requests/17/discussions");
    fixture.set(&format!("{root}/repository/branches/main"),json!({"commit":{"id":SHA}}));
    fixture.set(&path,json!([diff_thread("t1",21,"reviewer",false),diff_thread("t2",22,"reviewer",false)]));
    let client=fixture.client()?;let context=fixture.context();let handle=fixture.review_handle();let cancel=CancellationToken::new();
    let armed=noli_forge::review_watch::read_native(&client,&context,&handle,None,true,0,&cancel).await?;
    assert_eq!(armed.unresolved_threads,2);
    // One unresolved discussion is deleted and the other is resolved.
    fixture.set(&path,json!([diff_thread("t2",22,"reviewer",true)]));
    let after=noli_forge::review_watch::read_native(&client,&context,&handle,Some(&armed.cursor),true,60_000,&cancel).await?;
    assert_eq!(after.unresolved_threads,0,"a deleted discussion no longer blocks ready: {:?}",summaries(&after));
    assert!(!after.cursor.to_string().contains("\"21\""),"its id leaves the cursor");
    Ok(())
}

#[tokio::test]
async fn native_gitlab_ref_reads_report_the_projects_pipeline_setting()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Gitlab).await?;
    fixture.set("/api/v4/projects/71/repository/commits/topic",json!({"id":SHA}));
    let request=ForgeCiRequest {selection:ForgeCiSelection {git_ref:Some("topic".into()),..Default::default()},include_retried:false,offline:false};
    for required in [true,false] {
        fixture.replies.lock().get_mut("/api/v4/projects/71").unwrap().body["only_allow_merge_if_pipeline_succeeds"]=json!(required);
        let observed=forge_ci::read(&fixture.client()?,&fixture.context(),&request,&CancellationToken::new()).await?;
        assert_eq!(observed.requirements.pipeline_required,Some(required),"a CI read reports the project's setting");
        assert!(!observed.requirements.complete,"without a merge request, external requirements are unknown");
        // The ref watch alone treats the ref's newest pipeline and statuses as complete evidence.
        let watched=noli_forge::review_watch::read_ci_native(&fixture.client()?,&fixture.context(),"topic",None,&CancellationToken::new()).await?;
        assert!(!watched.green && watched.events.iter().any(|event|event.needs_action),"{:?}",summaries(&watched));
    }
    Ok(())
}

#[tokio::test]
async fn native_exact_run_watch_ignores_unavailable_sibling_collections()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=Fixture::start(provider).await?;
        if provider==ForgeKind::Gitlab {fixture.gitlab_synthetic_pipeline(SHA,"topic");}
        let collection=if provider==ForgeKind::Github {"/api/v3/repos/group/repo/actions/runs"}else{"/api/v4/projects/71/pipelines"};
        fixture.replies.lock().insert(collection.into(),Reply {status:403,body:json!({"message":"Sibling runs unavailable"}),link:None});
        let watched=noli_forge::review_watch::read_run_native(&fixture.client()?,&fixture.context(),&fixture.run_handle(),None,&CancellationToken::new()).await?;
        assert!(watched.green,"{provider:?}: the selected pipeline's successful jobs decide its outcome");
        assert!(!fixture.seen.lock().iter().any(|path|path.starts_with(collection) && !path.starts_with(&format!("{collection}/501"))));
        assert!(!fixture.seen.lock().iter().any(|path|path.ends_with("/statuses") || path.ends_with("/check-runs")));
    }
    Ok(())
}

#[tokio::test]
async fn native_gitlab_watch_reads_long_merge_requests_incrementally()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Gitlab).await?;
    let root="/api/v4/projects/71";
    let path=format!("{root}/merge_requests/17/discussions");
    fixture.set(&format!("{root}/repository/branches/main"),json!({"commit":{"id":SHA}}));
    // 450 notes: one review thread, then 449 system notes ("added 1 commit").
    let mut all=vec![diff_thread("thread",1,"alice",false)];
    all.extend((2..=450).map(|id|individual(id,"ci-actor","added 1 commit",true)));
    let publish=|all:&[Value]|{
        let pages=all.chunks(100).count();
        for (index,chunk) in all.chunks(100).enumerate() {
            let number=index+1;
            let link=(number<pages).then(||format!("<{}{path}?per_page=100&page={}>; rel=\"next\"",fixture.origin.web_base,number+1));
            fixture.replies.lock().insert(format!("{path}?page={number}"),Reply {status:200,body:json!(chunk),link});
        }
    };
    publish(&all);
    let client=fixture.client()?;let context=fixture.context();let handle=fixture.review_handle();let cancel=CancellationToken::new();
    let armed=noli_forge::review_watch::read_native(&client,&context,&handle,None,true,0,&cancel).await?;
    assert_eq!(armed.unresolved_threads,1);
    assert!(armed.events.iter().all(|e|!e.summary.contains("comment") && !e.summary.contains("thread from")),"history is the baseline: {:?}",summaries(&armed));
    // A reply on the oldest page and a new comment at the tail.
    all[0]["notes"].as_array_mut().unwrap().push(json!({"id":451,"type":"DiffNote","author":{"username":"bob"},"body":"agreed","system":false}));
    all.push(individual(452,"reviewer","please rebase",false));
    publish(&all);
    fixture.seen.lock().clear();
    let changed=noli_forge::review_watch::read_native(&client,&context,&handle,Some(&armed.cursor),true,0,&cancel).await?;
    let reported=summaries(&changed);
    assert!(reported.iter().any(|s|s.starts_with("comment from reviewer")),"{reported:?}");
    assert!(reported.iter().any(|s|s.starts_with("thread reply from bob")),"{reported:?}");
    let reads=fixture.seen.lock().iter().filter(|target|target.contains("/discussions")).count();
    assert_eq!(reads,4,"the tail from its last complete page plus two older pages, never the whole history");
    Ok(())
}

#[tokio::test]
async fn native_ci_ref_never_selects_another_refs_run_on_the_same_commit()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=Fixture::start(provider).await?;
        let github=provider==ForgeKind::Github;
        let root=if github {"/api/v3/repos/group/repo"} else {"/api/v4/projects/71"};
        {
            // A newer tag run or pipeline on the same commit is listed first.
            let mut replies=fixture.replies.lock();
            let list=format!("{root}/{}",if github {"actions/runs"} else {"pipelines"});
            let body=&mut replies.get_mut(&list).unwrap().body;
            let rows=if github {body["workflow_runs"].as_array_mut().unwrap()} else {body.as_array_mut().unwrap()};
            let mut tag=rows[0].clone();
            tag["id"]=json!(601);tag[if github {"head_branch"} else {"ref"}]=json!("v1");tag[if github {"event"} else {"source"}]=json!("push");
            tag[if github {"html_url"} else {"web_url"}]=json!(format!("{}/group/repo/{}601",fixture.origin.web_base,if github {"actions/runs/"} else {"-/pipelines/"}));
            rows.insert(0,tag);
        }
        fixture.set(&format!("{root}/{}topic",if github {"commits/"} else {"repository/commits/"}),if github {json!({"sha":SHA})} else {json!({"id":SHA})});
        let request=ForgeCiRequest {selection:ForgeCiSelection {git_ref:Some("topic".into()),..Default::default()},include_retried:false,offline:false};
        let observed=forge_ci::read(&fixture.client()?,&fixture.context(),&request,&CancellationToken::new()).await?;
        let run=observed.selected_run.as_ref().unwrap();
        assert_eq!((run.handle.resource.clone(),run.git_ref.as_str()),(fixture.run_handle().resource,"topic"),"{provider:?}");
        assert!(observed.runs.iter().all(|run|run.git_ref=="topic"),"{provider:?}: another ref's run on the same commit is not this ref's CI");
        assert!(fixture.seen.lock().iter().any(|target|target.contains(if github {"branch=topic"} else {"ref=topic"})));
    }
    Ok(())
}

struct NativeThreadsFixture {client:ForgeClient,threads:Mutex<Value>}
impl noli_forge::transport::ForgeRequester for NativeThreadsFixture {
    fn origin(&self)->&ForgeOrigin {use noli_forge::transport::ForgeRequester;self.client.origin()}
    async fn request(&self,request:noli_forge::transport::ApiRequest,cancel:&CancellationToken)->std::result::Result<noli_forge::transport::ApiResponse,noli_forge::ForgeError> {
        use noli_forge::transport::{ForgeRequester,ApiResponse,ApiBody,Validators};
        if request.is_graphql_read() {
            return Ok(ApiResponse {status:200,headers:Default::default(),body:ApiBody::Bytes(serde_json::to_vec(&json!({"data":{"repository":{"pullRequest":{"reviewThreads":{"pageInfo":{"hasNextPage":false},"nodes":self.threads.lock().clone()}}}}})).unwrap()),validators:Validators::default(),truncation:None});
        }
        self.client.request(request,cancel).await
    }
}
#[tokio::test]
async fn native_github_watch_conversation_bot_and_resolution_fixtures()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Github).await?;
    let root="/api/v3/repos/group/repo";
    let comments=format!("{root}/issues/17/comments");let reviews=format!("{root}/pulls/17/reviews");
    fixture.set(&comments,json!([]));fixture.set(&reviews,json!([]));
    fixture.set(&format!("{root}/branches/main"),json!({"name":"main","commit":{"sha":SHA}}));
    let client=NativeThreadsFixture {client:fixture.client()?,threads:Mutex::new(json!([]))};
    let context=fixture.context();let handle=fixture.review_handle();let cancel=CancellationToken::new();
    let baseline=noli_forge::review_watch::read_native(&client,&context,&handle,None,true,0,&cancel).await?;
    fixture.set(&comments,json!([{"id":1,"user":{"login":"reviewer"},"body":"comment","html_url":"https://forge.example/comment/1"},{"id":2,"user":{"login":"ci-actor"},"body":"self"},{"id":3,"user":{"login":"vercel[bot]"},"body":"deploy"},{"id":4,"user":{"login":"greptile[bot]"},"body":format!("{SHA} Verdict: clean"),"html_url":"https://forge.example/comment/4"}]));
    fixture.set(&reviews,json!([{"id":5,"user":{"login":"reviewer"},"state":"APPROVED","body":"","html_url":"https://forge.example/review/5"},{"id":6,"user":{"login":"ci-actor"},"state":"APPROVED"}]));
    *client.threads.lock()=json!([{"isResolved":false,"path":"src/a.rs","line":7,"comments":{"pageInfo":{"hasNextPage":false},"nodes":[{"id":"t1","author":{"login":"reviewer"},"body":"thread","url":"https://forge.example/thread/1"},{"id":"t2","author":{"login":"other"},"body":"reply","url":"https://forge.example/thread/2"}]}}]);
    let changed=noli_forge::review_watch::read_native(&client,&context,&handle,Some(&baseline.cursor),true,0,&cancel).await?;
    let reported=summaries(&changed);
    for expected in ["comment from reviewer","review from reviewer","new thread","thread reply","greptile finished","unresolved"] {assert!(reported.iter().any(|s|s.contains(expected)),"{expected}: {reported:?}");}
    assert!(!reported.iter().any(|s|s.contains("ci-actor")||s.contains("vercel")));
    assert_eq!(changed.unresolved_threads,1);
    client.threads.lock()[0]["isResolved"]=json!(true);
    {let mut replies=fixture.replies.lock();replies.get_mut(&comments).unwrap().body[3]["body"]=json!(format!("{SHA} Verdict: needs work"));}
    let resolved=noli_forge::review_watch::read_native(&client,&context,&handle,Some(&changed.cursor),true,0,&cancel).await?;
    assert!(resolved.events.iter().any(|e|e.summary=="review thread resolved"));
    assert!(resolved.events.iter().any(|e|e.summary.starts_with("greptile summary changed")));
    assert!(!resolved.events.iter().any(|e|e.summary.starts_with("comment from")));
    // GitHub keeps the pull request's `base.sha` while the base branch advances:
    // movement is read from the branch itself.
    fixture.set(&format!("{root}/pulls/17/files"),json!([{"filename":"src/a.rs"}]));
    let b="b".repeat(40);let c="c".repeat(40);
    fixture.set(&format!("{root}/branches/main"),json!({"name":"main","commit":{"sha":b}}));
    fixture.set(&format!("{root}/compare/{SHA}...{b}"),json!({"files":[{"filename":"src/unrelated.rs"}]}));
    let unrelated=noli_forge::review_watch::read_native(&client,&context,&handle,Some(&resolved.cursor),true,0,&cancel).await?;
    assert!(!unrelated.events.iter().any(|e|e.summary.starts_with("base moved")));
    fixture.set(&format!("{root}/branches/main"),json!({"name":"main","commit":{"sha":c}}));
    fixture.set(&format!("{root}/compare/{b}...{c}"),json!({"files":[{"filename":"src/a.rs"}]}));
    let overlap=noli_forge::review_watch::read_native(&client,&context,&handle,Some(&unrelated.cursor),true,0,&cancel).await?;
    assert!(overlap.events.iter().any(|e|e.summary.starts_with("base moved")&&e.summary.contains("src/a.rs")),"{:?}",summaries(&overlap));
    assert_eq!(fixture.replies.lock()[&format!("{root}/pulls/17")].body["base"]["sha"],json!(SHA),"the pull request's base.sha never moved");
    Ok(())
}

#[tokio::test]
async fn native_gitlab_watch_uses_required_policy_without_inventing_bots_or_pipelines()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Gitlab).await?;
    let root="/api/v4/projects/71";
    let review=format!("{root}/merge_requests/17");
    {
        let mut rows=fixture.replies.lock();
        rows.get_mut(root).unwrap().body["only_allow_merge_if_pipeline_succeeds"]=json!(false);
        rows.get_mut(&review).unwrap().body["head_pipeline"]=Value::Null;
    }
    fixture.set(&format!("{root}/pipelines"),json!([]));
    fixture.set(&format!("{review}/status_checks"),json!([]));
    fixture.set(&format!("{review}/notes"),json!([]));
    fixture.set(&format!("{review}/discussions"),json!([]));
    fixture.set(&format!("{root}/repository/branches/main"),json!({"name":"main","commit":{"id":SHA}}));
    let client=fixture.client()?;
    let context=fixture.context();let handle=fixture.review_handle();let cancel=CancellationToken::new();
    let no_requirements=noli_forge::review_watch::read_native(&client,&context,&handle,None,true,0,&cancel).await?;
    assert!(no_requirements.green,"a complete empty native requirement set is ready without a review bot");
    assert_eq!(no_requirements.unresolved_threads,0);
    fixture.replies.lock().get_mut(root).unwrap().body["only_allow_merge_if_pipeline_succeeds"]=json!(true);
    let missing_pipeline=noli_forge::review_watch::read_native(&client,&context,&handle,None,true,0,&cancel).await?;
    assert!(!missing_pipeline.green,"an absent required pipeline still blocks");
    fixture.replies.lock().get_mut(root).unwrap().body["only_allow_merge_if_pipeline_succeeds"]=json!(false);
    fixture.set(&format!("{review}/status_checks"),json!([{"id":99,"name":"CodeRabbit","status":"pending"}]));
    let required_bot=noli_forge::review_watch::read_native(&client,&context,&handle,None,true,0,&cancel).await?;
    assert!(!required_bot.green,"provider-required checks are not exempted by bot identity");
    fixture.set(&format!("{review}/status_checks"),json!([{"id":99,"name":"CodeRabbit","status":"passed"}]));
    let passed=noli_forge::review_watch::read_native(&client,&context,&handle,None,true,0,&cancel).await?;
    assert!(passed.green);
    Ok(())
}

#[tokio::test]
async fn native_pipeline_success_uses_run_outcome_independently_of_checks()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        let fixture=Fixture::start(provider).await?;
        let github=provider==ForgeKind::Github;
        if !github {fixture.gitlab_synthetic_pipeline(SHA,"topic");}
        let root=if github {"/api/v3/repos/group/repo"}else{"/api/v4/projects/71"};
        let run_path=format!("{root}/{}",if github {"actions/runs/501"}else{"pipelines/501"});
        fixture.set(&format!("{root}/{}",if github {"commits/topic"}else{"repository/commits/topic"}),if github {json!({"sha":SHA})}else{json!({"id":SHA})});
        // Pipeline success does not depend on permission to inspect required-check policy.
        let checks_path=format!("{root}/{}",if github {"branches/main/protection/required_status_checks"}else{"merge_requests/17/status_checks"});
        fixture.replies.lock().get_mut(&checks_path).unwrap().status=403;
        let client=fixture.client()?;let context=fixture.context();let cancel=CancellationToken::new();
        let targets=[WatchTarget::Review {handle:fixture.review_handle(),classes:vec![ReviewWatchClass::Checks]},WatchTarget::GitRef {repository:context.repository.clone(),git_ref:"topic".into()},WatchTarget::Ci {handle:fixture.run_handle()}];
        let cases=if github {vec![("queued",None,false,false,false),("in_progress",None,false,false,false),("waiting",None,false,false,true),("completed",Some("skipped"),false,false,true),("completed",Some("neutral"),false,false,true),("completed",None,false,false,true),("completed",Some("failure"),false,true,true),("completed",Some("cancelled"),false,true,true),("completed",Some("success"),true,false,false)]}
            else {vec![("pending",None,false,false,false),("running",None,false,false,false),("manual",None,false,false,true),("skipped",None,false,false,true),("unknown",None,false,false,true),("failed",None,false,true,true),("canceled",None,false,true,true),("success",None,true,false,false)]};
        for target in &targets {
            let mut cursor=None;
            for (status,conclusion,success,failure,attention) in &cases {
                {let mut replies=fixture.replies.lock();let run=&mut replies.get_mut(&run_path).unwrap().body;run["status"]=json!(status);if github {run["conclusion"]=json!(conclusion);}}
                let observed=noli_forge::review_watch::read_pipeline_native(&client,&context,target,cursor.as_ref(),&cancel).await?;
                assert_eq!((observed.green,observed.pipeline_failed),(*success,*failure),"{provider:?} {status} {conclusion:?}");
                assert_eq!(observed.pipeline_link.as_deref(),Some(fixture.run_handle().web_url.as_str()));
                assert_eq!(observed.events[0].needs_action,*attention);
                let unchanged=noli_forge::review_watch::read_pipeline_native(&client,&context,target,Some(&observed.cursor),&cancel).await?;
                assert!(unchanged.events.is_empty(),"unchanged pipeline state must not keep waking the agent");
                cursor=Some(observed.cursor);
            }
        }
        assert!(!fixture.seen.lock().iter().any(|path|path.contains("status_checks")||path.ends_with("/statuses")),"unrelated policy/status reads cannot block pipeline watching");
    }
    Ok(())
}

#[tokio::test]
async fn native_pipeline_success_missing_pipeline_stays_pending()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Gitlab).await?;
    fixture.replies.lock().get_mut("/api/v4/projects/71/merge_requests/17").unwrap().body["head_pipeline"]=Value::Null;
    fixture.set("/api/v4/projects/71/pipelines",json!([]));
    let target=WatchTarget::Review {handle:fixture.review_handle(),classes:vec![ReviewWatchClass::Checks]};
    let observed=noli_forge::review_watch::read_pipeline_native(&fixture.client()?,&fixture.context(),&target,None,&CancellationToken::new()).await?;
    assert!(!observed.green && !observed.pipeline_failed);
    assert!(observed.pipeline_link.is_none());
    assert!(observed.events[0].needs_action);
    Ok(())
}

#[tokio::test]
async fn native_pipeline_success_rejects_mid_read_head_retry_and_status_changes()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        for change in ["head","retry","status"] {
            let fixture=Fixture::start(provider).await?;
            let github=provider==ForgeKind::Github;
            if !github {fixture.gitlab_synthetic_pipeline(SHA,"topic");}
            let root=if github {"/api/v3/repos/group/repo"}else{"/api/v4/projects/71"};
            let gate=fixture.pause("/jobs");
            let client=fixture.client()?;let context=fixture.context();let cancel=CancellationToken::new();
            let target=WatchTarget::Review {handle:fixture.review_handle(),classes:vec![ReviewWatchClass::Checks]};
            let (observed,changed)=tokio::join!(noli_forge::review_watch::read_pipeline_native(&client,&context,&target,None,&cancel),async {
                tokio::time::timeout(std::time::Duration::from_secs(10),gate.entered.notified()).await?;
                {
                    let mut replies=fixture.replies.lock();
                    match change {
                        "head"=>{let review=&mut replies.get_mut(&format!("{root}/{}",if github {"pulls/17"}else{"merge_requests/17"})).unwrap().body;if github {review["head"]["sha"]=json!("2".repeat(40));}else{review["sha"]=json!("2".repeat(40));}},
                        "retry" if github=>replies.get_mut(&format!("{root}/actions/runs/501")).unwrap().body["run_attempt"]=json!(3),
                        "retry"=>replies.get_mut(&format!("{root}/pipelines/501/jobs?include_retried=false")).unwrap().body[0]["id"]=json!(900),
                        _=>{let run=&mut replies.get_mut(&format!("{root}/{}",if github {"actions/runs/501"}else{"pipelines/501"})).unwrap().body;if github {run["conclusion"]=json!("failure");}else{run["status"]=json!("failed");}},
                    }
                }
                gate.release.notify_one();
                Ok::<_,Box<dyn std::error::Error+Send+Sync>>(())
            });
            changed?;
            assert!(matches!(observed,Err(noli_forge::ForgeError::Conflict(_))),"{provider:?} {change}: {observed:?}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn native_pipeline_success_review_requires_current_head_or_proven_synthetic_ancestry()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Gitlab).await?;
    fixture.gitlab_synthetic_pipeline(SHA,"topic");
    fixture.replies.lock().get_mut("/api/v4/projects/71/merge_requests/17").unwrap().body["sha"]=json!("4".repeat(40));
    let target=WatchTarget::Review {handle:fixture.review_handle(),classes:vec![ReviewWatchClass::Checks]};
    let client=fixture.client()?;let context=fixture.context();let cancel=CancellationToken::new();
    assert!(noli_forge::review_watch::read_pipeline_native(&client,&context,&target,None,&cancel).await.is_err(),"a successful ordinary pipeline for the previous review head is not current CI");
    fixture.replies.lock().get_mut("/api/v4/projects/71/merge_requests/17").unwrap().body["sha"]=json!(SHA);
    for (synthetic,git_ref) in SYNTHETIC_CASES {
        fixture.gitlab_synthetic_pipeline(synthetic,git_ref);
        fixture.set("/api/v4/projects/71/repository/merge_base",json!({"id":SHA}));
        let observed=noli_forge::review_watch::read_pipeline_native(&client,&context,&target,None,&cancel).await?;
        assert!(observed.green,"current merged-result/train pipeline proves review-head ancestry");
        fixture.set("/api/v4/projects/71/repository/merge_base",json!({"id":"4".repeat(40)}));
        assert!(noli_forge::review_watch::read_pipeline_native(&client,&context,&target,None,&cancel).await.is_err(),"a synthetic pipeline excluding the current review head cannot succeed");
    }
    Ok(())
}

#[tokio::test]
async fn native_pipeline_success_fences_replacement_runs_but_keeps_exact_targets_pinned()->Result<()> {
    for provider in [ForgeKind::Github,ForgeKind::Gitlab] {
        for kind in ["review","ref","exact"] {
            let fixture=Fixture::start(provider).await?;
            let github=provider==ForgeKind::Github;
            if !github {fixture.gitlab_synthetic_pipeline(SHA,"topic");}
            let root=if github {"/api/v3/repos/group/repo"}else{"/api/v4/projects/71"};
            fixture.set(&format!("{root}/{}",if github {"commits/topic"}else{"repository/commits/topic"}),if github {json!({"sha":SHA})}else{json!({"id":SHA})});
            let client=fixture.client()?;let context=fixture.context();let cancel=CancellationToken::new();
            let target=match kind {
                "review"=>WatchTarget::Review {handle:fixture.review_handle(),classes:vec![ReviewWatchClass::Checks]},
                "ref"=>WatchTarget::GitRef {repository:context.repository.clone(),git_ref:"topic".into()},
                _=>WatchTarget::Ci {handle:fixture.run_handle()},
            };
            let gate=fixture.pause("/jobs");
            let (observed,changed)=tokio::join!(noli_forge::review_watch::read_pipeline_native(&client,&context,&target,None,&cancel),async {
                tokio::time::timeout(std::time::Duration::from_secs(10),gate.entered.notified()).await?;
                {
                    let mut replies=fixture.replies.lock();
                    let mut newer=replies.get(&format!("{root}/{}",if github {"actions/runs/501"}else{"pipelines/501"})).unwrap().body.clone();
                    newer["id"]=json!(502);newer["status"]=json!(if github {"queued"}else{"running"});
                    newer[if github {"html_url"}else{"web_url"}]=json!(format!("{}/group/repo/{}502",fixture.origin.web_base,if github {"actions/runs/"}else{"-/pipelines/"}));
                    if github {newer["conclusion"]=Value::Null;}
                    replies.get_mut(&format!("{root}/{}",if github {"actions/runs"}else{"pipelines"})).unwrap().body=if github {json!({"workflow_runs":[newer.clone()]})}else{json!([newer.clone()])};
                    if !github {replies.get_mut(&format!("{root}/merge_requests/17")).unwrap().body["head_pipeline"]=newer;}
                }
                gate.release.notify_one();
                Ok::<_,Box<dyn std::error::Error+Send+Sync>>(())
            });
            changed?;
            if kind=="exact" {assert!(observed?.green,"exact target stays pinned to successful run 501");}
            else {assert!(matches!(observed,Err(noli_forge::ForgeError::Conflict(_))),"{provider:?} {kind}: {observed:?}");}
        }
    }
    Ok(())
}

#[tokio::test]
async fn native_pipeline_success_keeps_existing_collection_bound()->Result<()> {
    let fixture=Fixture::start(ForgeKind::Github).await?;
    let seed=fixture.replies.lock().get("/api/v3/repos/group/repo/actions/runs/501").unwrap().body.clone();
    let runs:Vec<_>=(0..21).map(|index| {
        let mut run=seed.clone();let id=501-index;
        run["id"]=json!(id);run["html_url"]=json!(format!("{}/group/repo/actions/runs/{id}",fixture.origin.web_base));
        if index>0 {run["conclusion"]=json!("failure");}
        run
    }).collect();
    fixture.set("/api/v3/repos/group/repo/actions/runs",json!({"total_count":21,"workflow_runs":runs}));
    let target=WatchTarget::Review {handle:fixture.review_handle(),classes:vec![ReviewWatchClass::Checks]};
    let observed=noli_forge::review_watch::read_pipeline_native(&fixture.client()?,&fixture.context(),&target,None,&CancellationToken::new()).await?;
    assert!(observed.green,"the unchanged newest run succeeds despite 20 older runs on the same commit");
    Ok(())
}
