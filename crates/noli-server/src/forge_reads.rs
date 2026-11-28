//! Both Tasks and thread inspection derive authority from persisted Noli associations.
use noli_core::{ForgeRemoteBinding, ForgeRemoteDirection};
use noli_ui_api::{ForgeActorBinding, ForgeReadOwner, ForgeRepositoryRef, RepositoryIdentity};
use crate::runtime::{Failure, Result, Runtime};

#[derive(PartialEq, Eq)]
pub(crate) struct ForgeReadAuthority {
    pub(crate) repository: ForgeRepositoryRef,
    source: ReadSource,
    pub(crate) binding: ForgeActorBinding,
}
#[derive(PartialEq, Eq)]
enum ReadSource {
    Thread { project: Option<String>, path: String, branch: String, target: RepositoryIdentity, head: RepositoryIdentity },
    Repository { project: String, path: String, remote: ForgeRemoteBinding },
}
fn changed() -> Failure { Failure::conflict("forge_context_changed", "The repository source or acting account changed during the read.") }

fn repository_read_source(core: &noli_core::Core, repository: &ForgeRepositoryRef, candidates: Vec<noli_core::ProjectId>) -> Result<ReadSource> {
    for project_id in candidates {
        let project = match core.project(&project_id) {
            Ok(project) => project,
            // Candidate enumeration and canonical loading use separate Core locks.
            Err(noli_core::CoreError::UnknownProject(_)) => continue,
            Err(error) => return Err(error.into()),
        };
        let Some(identity) = project.repository.as_ref().filter(|identity| identity.repository_ref().as_ref() == Some(repository)) else { continue; };
        let Some(remote) = core.forge_remote_binding(&project_id, &identity.remote, ForgeRemoteDirection::Fetch, &identity.key)? else { continue; };
        if remote.origin != repository.origin || remote.stable.as_ref() != Some(&repository.id) { continue; }
        let known = core.forge_repository(repository)?.ok_or_else(changed)?;
        if known.repository != *repository || known.path != identity.path { return Err(changed()); }
        return Ok(ReadSource::Repository { project: project.id, path: project.path, remote });
    }
    Err(Failure::input("forge_source_missing", "Connect this repository from a Noli project before browsing its issues or CI."))
}

/// Same authorized client and request bounds; only scheduler priority changes.
pub(crate) struct PriorityRequester<'a> {
    client: &'a crate::forge_accounts::AuthorizedForgeClient,
    priority: noli_forge::transport::Priority,
}
impl<'a> PriorityRequester<'a> {
    pub(crate) fn new(client: &'a crate::forge_accounts::AuthorizedForgeClient, priority: noli_forge::transport::Priority) -> Self { Self { client, priority } }
}
impl noli_forge::transport::ForgeRequester for PriorityRequester<'_> {
    fn origin(&self) -> &noli_ui_api::ForgeOrigin { noli_forge::transport::ForgeRequester::origin(self.client) }
    fn native_account_evidence(&self, context: &noli_ui_api::ForgeCacheContext) -> std::result::Result<Option<noli_forge::transport::NativeAccountEvidence<'_>>,noli_forge::ForgeError> {
        noli_forge::transport::ForgeRequester::native_account_evidence(self.client,context)
    }
    async fn request(&self, mut request: noli_forge::transport::ApiRequest, cancel: &tokio_util::sync::CancellationToken) -> std::result::Result<noli_forge::transport::ApiResponse,noli_forge::ForgeError> {
        request.priority=self.priority;
        noli_forge::transport::ForgeRequester::request(self.client,request,cancel).await
    }
}

impl Runtime {
    async fn forge_read_summary(&self, thread: &str) -> Result<noli_ui_api::ThreadSummary> {
        let runtime = self.shared().ok_or_else(|| Failure::conflict("runtime_stopped", "Noli is shutting down."))?;
        let thread = thread.to_owned();
        tokio::task::spawn_blocking(move || runtime.summary(&thread)).await
            .map_err(|_| Failure::internal("forge_read_summary", "Forge thread authority could not be read."))?
    }
    pub(crate) async fn derive_forge_read_authority(&self, owner: &ForgeReadOwner) -> Result<ForgeReadAuthority> {
        let (repository, source, expected_account) = match owner {
            ForgeReadOwner::Thread { thread_id } => {
                let before = self.forge_read_summary(thread_id).await?;
                let branch = crate::workspace::current_branch(&self.host, &before.workspace.path).await?
                    .ok_or_else(|| Failure::input("forge_branch_missing", "Attach a branch before inspecting its native forge resources."))?;
                // Re-read effective Git config, remote refs and source associations, not a reusable UI observation.
                let context = self.discover_current_forge_context(before.project_id.as_deref(), &before.workspace.path, &branch).await?;
                let after = self.forge_read_summary(thread_id).await?;
                if before.project_id != after.project_id || before.workspace.path != after.workspace.path { return Err(changed()); }
                let repository = context.target.repository_ref()
                    .ok_or_else(|| Failure::input("forge_repository_missing", "Connect the thread's native repository in Forge settings."))?;
                (repository, ReadSource::Thread { project: after.project_id, path: after.workspace.path, branch, target: context.target, head: context.head }, None)
            },
            ForgeReadOwner::Repository { repository, account } => {
                // A registered origin or account alone is not a known Noli repository source.
                let selected = repository.clone();
                let source = self.core_blocking(move |core| repository_read_source(core, &selected, core.forge_repository_project_ids(&selected)?)).await?;
                (repository.clone(), source, Some(account))
            },
        };
        let binding = self.forge_read_binding(&repository).await?.ok_or_else(|| Failure::input("forge_actor_missing", "Select an acting account for this repository in Forge settings."))?;
        if expected_account.is_some_and(|account| account != &binding.account) { return Err(changed()); }
        Ok(ForgeReadAuthority { repository, source, binding })
    }

    async fn forge_read_binding(&self, repository: &ForgeRepositoryRef) -> Result<Option<ForgeActorBinding>> {
        let repository = repository.clone();
        self.core_blocking(move |core| Ok(core.forge_actor_binding(&repository)?)).await
    }

    pub(crate) async fn forge_read_authority(&self, owner: &ForgeReadOwner) -> Result<ForgeReadAuthority> {
        self.forge_read_authority_with_priority(owner,noli_forge::transport::Priority::Interactive,&tokio_util::sync::CancellationToken::new()).await
    }
    pub(crate) async fn forge_read_authority_with_priority(&self, owner: &ForgeReadOwner, priority:noli_forge::transport::Priority, cancel:&tokio_util::sync::CancellationToken) -> Result<ForgeReadAuthority> {
        let authority = self.derive_forge_read_authority(owner).await?;
        // Installation membership can perform HTTP. Source ownership must be recaptured after it settles.
        let client = self.forge_accounts().client_for_repository_with_priority(&authority.repository,priority,cancel).await.map_err(Failure::forge)?;
        let current = self.derive_forge_read_authority(owner).await?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if current != authority || self.forge_read_binding(&authority.repository).await?.as_ref() != Some(&authority.binding) {
            return Err(changed());
        }
        Ok(authority)
    }

    pub(crate) async fn ensure_forge_read_authority(&self, owner: &ForgeReadOwner, expected: &ForgeReadAuthority) -> Result<()> {
        if self.forge_read_authority(owner).await? != *expected { return Err(changed()); }
        Ok(())
    }
    pub(crate) async fn ensure_forge_read_authority_with_priority(&self, owner:&ForgeReadOwner, expected:&ForgeReadAuthority, priority:noli_forge::transport::Priority, cancel:&tokio_util::sync::CancellationToken)->Result<()> {
        if self.forge_read_authority_with_priority(owner,priority,cancel).await?!=*expected {return Err(changed());}
        Ok(())
    }
    pub(crate) async fn forge_cache_authority(&self, owner: &ForgeReadOwner) -> Result<(ForgeReadAuthority, crate::forge_accounts::ForgeCacheLease)> {
        let authority = self.derive_forge_read_authority(owner).await?;
        let lease = self.forge_accounts().cache_lease_for_repository(&authority.repository).await.map_err(Failure::forge)?;
        self.ensure_forge_cache_authority(owner, &authority, &lease).await?;
        Ok((authority, lease))
    }

    pub(crate) async fn ensure_forge_cache_authority(&self, owner: &ForgeReadOwner, expected: &ForgeReadAuthority, lease: &crate::forge_accounts::ForgeCacheLease) -> Result<()> {
        if self.derive_forge_read_authority(owner).await? != *expected { return Err(changed()); }
        lease.ensure_current().await.map_err(Failure::forge)?;
        let context = lease.context();
        if context.repository != expected.repository || context.account != expected.binding.account
            || context.binding_generation != Some(expected.binding.generation) { return Err(changed()); }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader}, path::Path, process::{Child, Command, Stdio}, sync::Arc, time::Duration};
    use noli_core::{CommandId, DecidedEvent, ProjectId, ThreadId};
    use noli_ui_api::*;
    use crate::runtime::{RuntimeConfig, ServerIdentity};
    use tokio_util::sync::CancellationToken;

    // Real TLS membership reads with an explicitly seeded local test account, not authentication qualification.
    const SERVER: &str = r#"
import http.server, json, pathlib, ssl, sys, threading, time, urllib.parse
root = pathlib.Path(sys.argv[1])
lock = threading.Lock()
def repository(id, base):
    name = 'team/a' if id == 17 else 'team/b'
    return {'id':id,'node_id':'R_'+str(id),'full_name':name,'path_with_namespace':name,'html_url':base+'/'+name,'web_url':base+'/'+name,'default_branch':'main','archived':False,'permissions':{'pull':True,'push':True,'admin':False}}
class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def log_message(self, *args): pass
    def send_json(self, body):
        payload = json.dumps(body).encode()
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length',str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
    def do_POST(self):
        self.rfile.read(int(self.headers.get('Content-Length','0')))
        if self.path != '/api/graphql' or self.headers.get('Authorization') != 'Bearer read-authority-fixture':
            self.send_error(403); return
        self.send_json(json.loads((root/'graphql.json').read_text()))
    def do_GET(self):
        path = urllib.parse.unquote(self.path.split('?')[0]).removeprefix('/api/v3/').removeprefix('/api/v4/')
        if self.headers.get('Authorization') != 'Bearer read-authority-fixture':
            self.send_error(401); return
        base = 'https://127.0.0.1:'+str(self.server.server_port)
        installation = {'id':41,'app_id':167,'client_id':'read-authority-public-client','repository_selection':'selected','suspended_at':None,'suspended_by':None,'permissions':{'issues':'write','metadata':'read'}}
        if path == 'user': body = {'id':7,'login':'fixture','username':'fixture'}
        elif path == 'meta': body = {'installed_version':'3.17.0'}
        elif path in ('version','metadata'): body = {'version':'18.6.0','enterprise':False}
        elif path == 'personal_access_tokens/self': body = {'id':1,'user_id':7,'active':True,'revoked':False,'scopes':['read_api']}
        elif path == 'search/issues': body = {'total_count':1,'incomplete_results':False,'items':[{'id':91,'node_id':'I_91','number':7,'title':'Cached native issue','body':'Private cached body','state':'open','labels':[],'assignees':[],'milestone':None,'created_at':'2026-01-01T00:00:00Z','updated_at':'2026-01-01T00:00:00Z','html_url':base+'/team/a/issues/7','repository_url':base+'/api/v3/repos/team/a'}]}
        elif path == 'projects/17/issues/7/links': body = json.loads((root/'links.json').read_text())
        elif path == 'user/installations': body = {'total_count':1,'installations':[installation]}
        elif path == 'user/installations/41': body = installation
        elif path == 'user/installations/41/repositories':
            with lock:
                pause = (root/'arm').exists()
                if pause: (root/'arm').unlink()
            if pause:
                (root/'entered').touch()
                deadline = time.monotonic() + 60
                while not (root/'release').exists() and time.monotonic() < deadline: time.sleep(.01)
                if not (root/'release').exists(): self.send_error(504); return
            body = {'total_count':2,'repositories':[repository(17,base),repository(18,base)]}
        elif path in ('repos/team/a','repositories/17','repos/team/b','repositories/18','projects/team/a','projects/17','projects/team/b','projects/18'):
            id = 17 if path in ('repos/team/a','repositories/17','projects/team/a','projects/17') else 18
            body = repository(id,base)
        else: self.send_error(404); return
        self.send_json(body)
server = http.server.ThreadingHTTPServer(('127.0.0.1',0),Handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(root/'cert.pem',root/'key.pem')
server.socket = context.wrap_socket(server.socket,server_side=True)
print(server.server_port,flush=True)
server.serve_forever()
"#;
    struct Provider(Child);
    impl Drop for Provider { fn drop(&mut self) { let _=self.0.kill(); let _=self.0.wait(); } }
    fn command(root: &Path, program: &str, args: &[&str]) {
        assert!(Command::new(program).current_dir(root).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success(),"fixture {program} failed");
    }
    #[derive(Clone, Copy)]
    enum Campaign { Membership { thread: bool, publication: bool }, Cache, Graphql, Sources }
    async fn campaign(scenario: Campaign) {
        let (thread,publication)=match scenario {Campaign::Membership {thread,publication}=>(thread,publication),_=>(false,false)};
        let directory=tempfile::tempdir().unwrap(); let root=directory.path();
        crate::tls_fixture::write_certificates(root,"Read Fixture CA");
        let mut child=Command::new(crate::test_support::PYTHON).args(["-u","-c",SERVER]).arg(root).stdin(Stdio::null()).stdout(Stdio::piped()).spawn().unwrap();
        let mut port=String::new(); BufReader::new(child.stdout.take().unwrap()).read_line(&mut port).unwrap();
        let provider=Provider(child); let base=format!("https://127.0.0.1:{}",port.trim().parse::<u16>().unwrap());
        let checkout=root.join("checkout"); std::fs::create_dir(&checkout).unwrap();
        command(&checkout,"git",&["init","--initial-branch=main"]);
        command(&checkout,"git",&["-c","user.name=Fixture","-c","user.email=fixture@example.invalid","commit","--allow-empty","-m","Fixture"]);
        for (remote,name) in [("origin","a"),("alternate","b")] {
            command(&checkout,"git",&["remote","add",remote,&format!("{base}/team/{name}.git")]);
            command(&checkout,"git",&["update-ref",&format!("refs/remotes/{remote}/main"),"HEAD"]);
        }
        command(&checkout,"git",&["config","branch.main.remote","origin"]);
        command(&checkout,"git",&["config","branch.main.merge","refs/heads/main"]);
        let runtime=Runtime::with_factory(Arc::new(noli_core::Core::open(&root.join("runtime.sqlite")).unwrap()),RuntimeConfig {
            identity:ServerIdentity {server_id:"read-authority-fixture".into(),server_version:"fixture".into(),started_ms:0},
            data_dir:root.into(),host:noli_host::Host::local(),
            launcher:Arc::new(noli_adapter_omp::LocalLauncher {binary:Some("/nonexistent/read-fixture".into()),path:None}),
            omp_path:None,secrets:Arc::new(crate::secrets::FileStore::new(root.join("secrets.json"))),live:Arc::new(|_,_|{}),
        },Arc::new(|_|Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap();
        let project=ProjectId::new("read-project");
        runtime.core().apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectAdded {project_id:project.clone(),name:"Read fixture".into(),path:checkout.display().to_string(),is_git:true,default_branch:Some("main".into())}],vec![]).unwrap();
        let kind=if matches!(scenario,Campaign::Graphql) {ForgeKind::Gitlab} else {ForgeKind::Github};
        let mut origin=noli_forge::origins::default_origin(kind,&base).unwrap();
        origin.ca_policy=Some(runtime.register_forge_ca_policy(&std::fs::read(root.join("ca.pem")).unwrap()).unwrap());
        runtime.configure_forge_origin(&origin).unwrap();
        let cancel=CancellationToken::new();
        let account=runtime.forge_accounts().connect_token(&origin.id,zeroize::Zeroizing::new("read-authority-fixture".into()),ForgeCredentialScope::ThisMachine,&cancel).await.unwrap();
        let mut identities=Vec::new();
        for remote in ["origin","alternate"] {
            let mut identity=runtime.discover_forge_remote(project.as_str(),checkout.to_str().unwrap(),remote,ForgeRemoteDirection::Fetch).await.unwrap();
            let resolved=runtime.resolve_forge_identity_for_account(project.as_str(),ForgeRemoteDirection::Fetch,&mut identity,&account.id,&cancel).await.unwrap();
            runtime.forge_accounts().bind_repository(&resolved.repository,&account.id).unwrap();
            identities.push(identity);
        }
        runtime.core().apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectRepositorySet {project_id:project.clone(),repository:Some(identities[0].clone())}],vec![]).unwrap();
        // Seed only this private test metadata to exercise production installation membership I/O.
        if kind==ForgeKind::Github {
            let mut app_account=account.clone(); app_account.method=ForgeAuthMethod::GithubApp;app_account.installations=vec!["41".into()];app_account.authorization_generation+=1;
            assert!(runtime.core().compare_exchange_forge_account(Some(&account),&app_account).unwrap());
        }
        let a=identities[0].repository_ref().unwrap();
        let binding=runtime.core().forge_actor_binding(&a).unwrap();
        let owner=if thread {
            runtime.core().decide(&ThreadId::new("read-thread"),&[DecidedEvent::ThreadCreated {
                project_id:Some(project.clone()),title:"Read fixture".into(),
                workspace:Workspace {kind:WorkspaceKind::Checkout,path:checkout.display().to_string(),branch:Some("main".into()),base:None},
                settings:ThreadSettings { prewalk:None, auto_compaction: None, extended_context: None, approval:ApprovalMode::Never,model:None,thinking:None,profile:None },
            }]).unwrap();
            ForgeReadOwner::Thread {thread_id:"read-thread".into()}
        } else {ForgeReadOwner::Repository {repository:a.clone(),account:account.id.clone()}};
        if matches!(scenario, Campaign::Sources) {
            let known = runtime.core().forge_repository(&a).unwrap().unwrap();
            let other_origin = noli_forge::origins::default_origin(ForgeKind::Github, "https://other.example").unwrap();
            runtime.core().put_forge_origin(&other_origin).unwrap();
            let mut other_repository = known.clone();
            other_repository.repository.origin = other_origin.id.clone();
            runtime.core().put_forge_repository(&other_repository, None, 1).unwrap();
            let gitlab_origin = noli_forge::origins::default_origin(ForgeKind::Gitlab, "https://gitlab.example").unwrap();
            runtime.core().put_forge_origin(&gitlab_origin).unwrap();
            let mut gitlab_repository = known.clone();
            gitlab_repository.repository = ForgeRepositoryRef { origin: gitlab_origin.id.clone(),
                id: StableRepositoryId::Gitlab { project_id: a.id.provider_id().into() } };
            runtime.core().put_forge_repository(&gitlab_repository, None, 1).unwrap();
            for (id, name) in [("source-z", "A source"), ("source-a", "A source"),
                ("push-only", "Before"), ("unresolved", "Before"), ("stale-locator", "Before"),
                ("wrong-remote", "Before"), ("other-origin", "Before"), ("other-provider", "Before"),
                ("unbound", "Before")] {
                let project_id = ProjectId::new(id);
                runtime.core().apply(None, &CommandId::generate(), vec![
                    DecidedEvent::ProjectAdded { project_id: project_id.clone(), name: name.into(),
                        path: root.join(id).display().to_string(), is_git: true, default_branch: None },
                    DecidedEvent::ProjectRepositorySet { project_id: project_id.clone(), repository: Some(identities[0].clone()) },
                ], vec![]).unwrap();
                if id == "unbound" { continue; }
                let reference = match id { "other-origin" => &other_repository.repository,
                    "other-provider" => &gitlab_repository.repository, _ => &a };
                let mut remote = ForgeRemoteBinding {
                    project_id, remote: if id == "wrong-remote" { "wrong".into() } else { identities[0].remote.clone() },
                    direction: if id == "push-only" { ForgeRemoteDirection::Push } else { ForgeRemoteDirection::Fetch },
                    locator_key: if id == "stale-locator" { "stale.example/old/repo".into() } else { identities[0].key.clone() },
                    origin: reference.origin.clone(), stable: if id == "unresolved" { None } else { Some(reference.id.clone()) },
                };
                runtime.core().bind_forge_remote(&remote).unwrap();
                if id == "source-a" {
                    remote.remote = "another-fetch".into();
                    runtime.core().bind_forge_remote(&remote).unwrap();
                }
            }
            // Poison only this disposable database. An eager full-project load, or an
            // eager load of all matching candidates, would prevent the issue response.
            let database = rusqlite::Connection::open(root.join("runtime.sqlite")).unwrap();
            database.execute("UPDATE project_forge SET repository = '{}' WHERE project_id IN ('source-z', 'push-only', 'unresolved', 'other-origin', 'other-provider', 'unbound')", []).unwrap();
            assert!(runtime.core().project(&ProjectId::new("unbound")).is_err());
            assert!(runtime.core().project(&ProjectId::new("source-z")).is_err());
            assert_issue_source(&runtime, &owner, "source-a", &cancel).await;
            runtime.core().rebuild_projections().unwrap();
            let mut moved = known.clone();
            moved.path = "team/renamed".into();
            moved.web_url = format!("{base}/team/renamed");
            moved.fetched_ms += 1;
            runtime.core().put_forge_repository(&moved, None, origin.revision).unwrap();
            runtime.core().rebuild_projections().unwrap();
            let current = runtime.core().project(&ProjectId::new("source-a")).unwrap().repository.unwrap();
            assert_eq!(current.path, moved.path);
            assert_eq!(current.key, identities[0].key);
            assert_issue_source(&runtime, &owner, "source-a", &cancel).await;
            let captured_candidates = runtime.core().forge_repository_project_ids(&a).unwrap();
            assert_eq!(captured_candidates.first(), Some(&ProjectId::new("source-a")));
            runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRemoved { project_id: ProjectId::new("source-a") }], vec![]).unwrap();
            database.execute("UPDATE project_forge SET repository = '{}' WHERE project_id = 'source-z'", []).unwrap();
            let malformed = repository_read_source(runtime.core(), &a, captured_candidates.clone());
            assert!(matches!(malformed, Err(Failure::Core(error)) if !matches!(error, noli_core::CoreError::UnknownProject(_))), "the removed first candidate must be skipped, but its malformed successor must remain an error");
            runtime.core().rebuild_projections().unwrap();
            let selected = repository_read_source(runtime.core(), &a, captured_candidates).unwrap();
            assert!(matches!(selected, ReadSource::Repository { project, .. } if project == "source-z"), "a removed first candidate must not hide the next qualified source");
            assert_issue_source(&runtime, &owner, "source-z", &cancel).await;
            runtime.core().remove_forge_bindings(&ProjectId::new("source-z")).unwrap();
            assert_issue_source(&runtime, &owner, project.as_str(), &cancel).await;
            for reference in [other_repository.repository, gitlab_repository.repository,
                ForgeRepositoryRef { origin: a.origin.clone(), id: StableRepositoryId::Github {
                    repository_id: a.id.provider_id().into(), node_id: "wrong-node".into() } }] {
                let wrong = ForgeReadOwner::Repository { repository: reference, account: account.id.clone() };
                assert_issue_source_missing(&runtime, &wrong, &cancel).await;
            }
            let wrong_account = ForgeReadOwner::Repository { repository: a.clone(), account: ForgeAccountId("not-the-actor".into()) };
            let wrong_account_error = runtime.forge_issues_request(&wrong_account, ForgeIssuesRequest {
                read: ForgeIssueRead::List { query: ForgeIssueQuery::Github { qualifiers: "is:open".into() }, page: 1 }, offline: false,
            }, &cancel).await.err().expect("wrong expected account must reject the consumer request").to_ui("source-lookup");
            assert_eq!(wrong_account_error.code, "forge_context_changed");
            runtime.core().remove_forge_bindings(&project).unwrap();
            assert_issue_source_missing(&runtime, &owner, &cancel).await;
            runtime.shutdown().await;
            return;
        }
        if matches!(scenario,Campaign::Cache) {
            let read=ForgeIssueRead::List {query:ForgeIssueQuery::Github {qualifiers:"is:open".into()},page:1};
            let online=runtime.forge_issues_request(&owner,ForgeIssuesRequest {read:read.clone(),offline:false},&cancel).await.unwrap();
            assert!(matches!(&online.snapshot.data,ForgeIssueData::List(page) if page.items.len()==1));
            let board_read=ForgeBoardRead::Discover {after:None};
            std::fs::write(root.join("graphql.json"),serde_json::to_vec(&serde_json::json!({"data":{"node":{"id":"R_17","projectsV2":{"nodes":[{"id":"PVT_1","title":"Cached board"}],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}})).unwrap()).unwrap();
            let board_online=runtime.forge_boards_request(&owner,ForgeBoardsRequest {read:board_read.clone(),offline:false},&cancel).await.unwrap();
            assert!(matches!(&board_online.snapshot.data,ForgeBoardData::Boards(page) if page.items.len()==1));
            let (authority,lease)=runtime.forge_cache_authority(&owner).await.unwrap();
            drop(provider); // The real native provider is now unreachable, not a synthetic error response.
            let actor_read=ForgeAccountsRequest::CacheContext {repository:a.clone()};
            assert_eq!(actor_read.meta().scope,noli_ui_api::Scope::Read);
            let ForgeAccountsResponse::CacheContext(local)=runtime.forge_accounts_request(actor_read.clone()).await.unwrap() else {panic!("local actor context")};
            assert_eq!(local,online.context,"cold-open actor discovery uses the exact local namespace without provider permissions");
            let cached=runtime.forge_issues_request(&owner,ForgeIssuesRequest {read:read.clone(),offline:true},&cancel).await.unwrap();
            assert_eq!(cached.snapshot.fetched_ms,online.snapshot.fetched_ms);
            assert!(matches!(cached.snapshot.freshness,ForgeFreshness::Stale {reason:ForgeStaleReason::Offline,..}));
            let board_cached=runtime.forge_boards_request(&owner,ForgeBoardsRequest {read:board_read.clone(),offline:true},&cancel).await.unwrap();
            assert_eq!(board_cached.snapshot.data,board_online.snapshot.data);
            assert_eq!(board_cached.snapshot.fetched_ms,board_online.snapshot.fetched_ms);
            assert!(matches!(board_cached.snapshot.freshness,ForgeFreshness::Stale {reason:ForgeStaleReason::Offline,..}));
            runtime.core().apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectRepositorySet {project_id:project.clone(),repository:Some(identities[1].clone())}],vec![]).unwrap();
            assert!(runtime.ensure_forge_cache_authority(&owner,&authority,&lease).await.is_err());
            assert!(runtime.forge_accounts_request(actor_read.clone()).await.is_err());
            assert!(runtime.forge_issues_request(&owner,ForgeIssuesRequest {read:read.clone(),offline:true},&cancel).await.is_err());
            assert!(runtime.forge_boards_request(&owner,ForgeBoardsRequest {read:board_read.clone(),offline:true},&cancel).await.is_err());
            runtime.core().apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectRepositorySet {project_id:project.clone(),repository:Some(identities[0].clone())}],vec![]).unwrap();
            let previous=runtime.core().forge_account(&account.id).unwrap().unwrap();let mut revoked=previous.clone();revoked.state=ForgeAccountState::Revoked;revoked.authorization_generation+=1;
            assert!(runtime.core().compare_exchange_forge_account(Some(&previous),&revoked).unwrap());
            assert!(runtime.ensure_forge_cache_authority(&owner,&authority,&lease).await.is_err());
            assert!(runtime.forge_accounts_request(actor_read).await.is_err());
            assert!(runtime.forge_issues_request(&owner,ForgeIssuesRequest {read,offline:true},&cancel).await.is_err());
            assert!(runtime.forge_boards_request(&owner,ForgeBoardsRequest {read:board_read,offline:true},&cancel).await.is_err());
            runtime.shutdown().await;return;
        }
        if matches!(scenario,Campaign::Graphql) {
            let handle=noli_forge::resources::resource_handle(&origin,&account.id,&a.id,ForgeResourceKind::Issue,ForgeResourceId::Gitlab {id:"91".into(),number:Some("7".into())},format!("{base}/team/a/-/issues/7")).unwrap();
            for (codes,expected) in [(vec!["undefinedField"],"unsupported"),(vec!["undefinedField","undefinedType"],"unsupported"),(vec!["FORBIDDEN"],"denied"),(vec!["unknown"],"error"),(vec!["undefinedType","unknown"],"error")] {
                let errors:Vec<_>=codes.into_iter().map(|code|serde_json::json!({"message":"fixture schema/error","extensions":{"code":code}})).collect();
                std::fs::write(root.join("graphql.json"),serde_json::to_vec(&serde_json::json!({"errors":errors})).unwrap()).unwrap();
                let response=runtime.forge_issues_request(&owner,ForgeIssuesRequest {read:ForgeIssueRead::Relations {handle:handle.clone(),kind:ForgeIssueRelationKind::Children,page:1},offline:false},&cancel).await;
                if expected=="error" {assert!(response.is_err());continue;}
                let ForgeIssueData::Relations(value)=response.unwrap().snapshot.data else {panic!("relations")};
                if expected=="unsupported" {assert!(matches!(value.support,ForgeFeatureSupport::Unsupported {..}));}
                else {assert!(matches!(value.permission,ForgeAccountPermission::Denied {..}));}
            }
            std::fs::write(root.join("graphql.json"),serde_json::to_vec(&serde_json::json!({"data":{"namespace":{"workItem":{
                "id":"gid://gitlab/WorkItem/91","iid":"7","namespace":{"fullPath":"team/a"},
                "userPermissions":{"adminParentLink":false},
                "widgets":[{"__typename":"WorkItemWidgetHierarchy","children":{
                    "nodes":[{"id":"gid://gitlab/WorkItem/92","iid":"8","title":"Readable child","webUrl":format!("{base}/team/a/-/issues/8"),"namespace":{"fullPath":"team/a"}}],
                    "pageInfo":{"hasNextPage":false,"endCursor":null}
                }}]
            }}}})).unwrap()).unwrap();
            let response=runtime.forge_issues_request(&owner,ForgeIssuesRequest {read:ForgeIssueRead::Relations {handle:handle.clone(),kind:ForgeIssueRelationKind::Children,page:1},offline:false},&cancel).await.unwrap();
            let ForgeIssueData::Relations(children)=response.snapshot.data else {panic!("child relations")};
            assert!(matches!(children.support,ForgeFeatureSupport::Supported));
            assert_eq!(children.page.items.len(),1);
            assert_eq!(children.page.items[0].target.repository,a.id);
            assert_eq!(children.page.items[0].target.account,account.id);
            assert_eq!(children.page.items[0].target.resource,ForgeResourceId::Gitlab {id:"92".into(),number:Some("8".into())});
            let links:Vec<_>=(0..51).map(|index|serde_json::json!({"id":100+index,"iid":100+index,"project_id":17,"title":"Native mixed link","web_url":format!("{base}/team/a/-/issues/{}",100+index),"link_type":if index<50 {"relates_to"} else {"blocks"}})).collect();
            std::fs::write(root.join("links.json"),serde_json::to_vec(&links).unwrap()).unwrap();
            let response=runtime.forge_issues_request(&owner,ForgeIssuesRequest {read:ForgeIssueRead::Relations {handle:handle.clone(),kind:ForgeIssueRelationKind::Blocking,page:1},offline:false},&cancel).await.unwrap();
            assert!(matches!(response.snapshot.data,ForgeIssueData::Relations(value) if value.page.items.len()==1 && matches!(value.support,ForgeFeatureSupport::Supported)),"native list-all body must be filtered before presentation paging");
            std::fs::write(root.join("links.json"),serde_json::to_vec(&serde_json::json!([{"title":"x".repeat(1024*1024)}])).unwrap()).unwrap();
            assert!(runtime.forge_issues_request(&owner,ForgeIssuesRequest {read:ForgeIssueRead::Relations {handle,kind:ForgeIssueRelationKind::Related,page:1},offline:false},&cancel).await.is_err(),"native byte truncation cannot publish partial links");
            runtime.shutdown().await;return;
        }
        let original=runtime.forge_read_authority(&owner).await.unwrap();
        std::fs::write(root.join("arm"),"").unwrap();
        let reader=runtime.clone();let read_owner=owner.clone();
        let pending=tokio::spawn(async move {
            if publication {reader.ensure_forge_read_authority(&read_owner,&original).await}
            else {reader.forge_read_authority(&read_owner).await.map(|_|())}
        });
        tokio::time::timeout(Duration::from_secs(60),async {
            while !root.join("entered").exists() {tokio::time::sleep(Duration::from_millis(5)).await;}
        }).await.expect("membership endpoint was not reached");
        if thread {command(&checkout,"git",&["config","branch.main.remote","alternate"]);}
        else {runtime.core().apply(None,&CommandId::generate(),vec![DecidedEvent::ProjectRepositorySet {project_id:project,repository:Some(identities[1].clone())}],vec![]).unwrap();}
        assert_eq!(runtime.core().forge_actor_binding(&a).unwrap(),binding,"A's actor must remain unchanged");
        std::fs::write(root.join("release"),"").unwrap();
        assert!(pending.await.unwrap().is_err(),"source change during membership must reject acquisition/publication");
        runtime.shutdown().await;drop(provider);
    }
    async fn assert_issue_source(runtime: &Arc<Runtime>, owner: &ForgeReadOwner, expected: &str, cancel: &CancellationToken) {
        let authority = runtime.forge_read_authority(owner).await.unwrap();
        assert!(matches!(authority.source, ReadSource::Repository { project, .. } if project == expected));
        let response = runtime.forge_issues_request(owner, ForgeIssuesRequest {
            read: ForgeIssueRead::List { query: ForgeIssueQuery::Github { qualifiers: "is:open".into() }, page: 1 }, offline: false,
        }, cancel).await.unwrap();
        assert!(matches!(response.snapshot.data, ForgeIssueData::List(page) if page.items.len() == 1));
    }

    async fn assert_issue_source_missing(runtime: &Arc<Runtime>, owner: &ForgeReadOwner, cancel: &CancellationToken) {
        let error = runtime.forge_issues_request(owner, ForgeIssuesRequest {
            read: ForgeIssueRead::List { query: ForgeIssueQuery::Github { qualifiers: "is:open".into() }, page: 1 }, offline: false,
        }, cancel).await.err().expect("invalid source must reject the consumer request").to_ui("source-lookup");
        assert_eq!(error.code, "forge_source_missing");
    }

    #[tokio::test]
    async fn repository_issue_reads_select_only_current_ordered_native_sources() {
        tokio::time::timeout(Duration::from_secs(60), campaign(Campaign::Sources)).await.expect("source lookup controls must settle");
    }

    #[tokio::test]
    async fn membership_io_cannot_return_obsolete_project_or_same_path_thread_authority() {
        // One hang guard per campaign: each builds its own Runtime and provider,
        // so a loaded host slows all four and a shared budget fails healthy runs.
        for thread in [false,true] {for publication in [false,true] {
            tokio::time::timeout(Duration::from_secs(60),campaign(Campaign::Membership {thread,publication})).await.expect("held membership campaign must settle");
        }}
    }
    #[tokio::test]
    async fn cached_github_app_issues_survive_provider_loss_but_not_local_revocation_or_source_change() {
        tokio::time::timeout(Duration::from_secs(60),campaign(Campaign::Cache)).await.expect("offline cache campaign must settle");
    }
    #[tokio::test]
    async fn native_gitlab_schema_capabilities_and_link_byte_limits_reach_issue_consumer() {
        tokio::time::timeout(Duration::from_secs(60),campaign(Campaign::Graphql)).await.expect("native GraphQL campaign must settle");
    }
}
