//! Current native forge associations, separate from historical project events.

use std::hash::{Hash, Hasher};

use noli_core::{ForgeRemoteBinding, ForgeRemoteDirection, ProjectId};
use noli_forge::origins::{ResolvedRepository, RepositorySelector, origin_for_url, probe_origin, resolve_repository, validate_origin};
use noli_forge::transport::{CaTrust, ForgeRequester};
use noli_ui_api::{ForgeAccountId, ForgeCaPolicyRef, ForgeOrigin, ForgeOriginId, ForgeRepository, RepositoryIdentity};
use tokio_util::sync::CancellationToken;

use crate::runtime::{Failure, Result, Runtime};

fn checked_ca_trust(policy: &ForgeCaPolicyRef, pem: &[u8]) -> Result<CaTrust> {
    let trust = CaTrust::from_pem(pem).map_err(Failure::forge)?;
    if trust.policy_ref() != *policy {
        return Err(Failure::input("forge_ca_mismatch", "Stored forge CA material does not match the configured policy."));
    }
    Ok(trust)
}

fn origin_revision(origins: &[ForgeOrigin]) -> u64 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for origin in origins {
        origin.id.hash(&mut hash);
        origin.revision.hash(&mut hash);
        origin.ca_policy.hash(&mut hash);
    }
    hash.finish()
}

impl Runtime {
    /// The configured origins and their revision hash, read on the blocking pool.
    pub(crate) async fn forge_origins_snapshot(&self) -> Result<(Vec<ForgeOrigin>, u64)> {
        self.core_blocking(|core| { let origins = core.forge_origins()?; let revision = origin_revision(&origins); Ok((origins, revision)) }).await
    }

    pub(crate) fn forge_origins(&self) -> Result<Vec<ForgeOrigin>> {
        Ok(self.core().forge_origins()?)
    }

    /// Runs synchronous Core work on the blocking pool; Core holds its connection lock.
    pub(crate) async fn core_blocking<T: Send + 'static>(&self, read: impl FnOnce(&noli_core::Core) -> Result<T> + Send + 'static) -> Result<T> {
        let core = self.core().clone();
        tokio::task::spawn_blocking(move || read(&core)).await
            .map_err(|_| Failure::internal("core_read", "A Noli database read failed."))?
    }

    /// Configuration revisions participate in local context invalidation. Probe ages do not.
    pub(crate) fn forge_origin_revision(&self) -> Result<u64> {
        Ok(origin_revision(&self.core().forge_origins()?))
    }

    /// Returns whether the stored configuration changed (and the reactor's
    /// observation generation with it).
    pub(crate) fn configure_forge_origin(&self, origin: &ForgeOrigin) -> Result<bool> {
        validate_origin(origin).map_err(Failure::forge)?;
        // Loading verifies that immutable material still matches the content reference.
        self.forge_ca_trust(origin.ca_policy.as_ref())?;
        let changed = self.core().put_forge_origin(origin)?;
        if changed {
            self.forge_accounts().origin_changed(&origin.id);
            self.reactor.invalidate();
            self.reactor.wake();
        }
        Ok(changed)
    }

    pub(crate) fn register_forge_ca_policy(&self, pem: &[u8]) -> Result<ForgeCaPolicyRef> {
        let trust = CaTrust::from_pem(pem).map_err(Failure::forge)?;
        let policy = trust.policy_ref();
        if let Some(stored) = self.core().forge_ca_policy(&policy)? {
            checked_ca_trust(&policy, &stored)?;
            return Ok(policy);
        }
        self.core().put_forge_ca_policy(&policy, pem)?;
        Ok(policy)
    }

    pub(crate) fn forge_ca_trust(&self, policy: Option<&ForgeCaPolicyRef>) -> Result<Option<CaTrust>> {
        let Some(policy) = policy else { return Ok(None); };
        let pem = self.core().forge_ca_policy(policy)?.ok_or_else(|| Failure::input(
            "forge_ca_missing", "The configured forge CA certificate is not available on this server.",
        ))?;
        checked_ca_trust(policy, &pem).map(Some)
    }

    /// Call only with an identity freshly discovered on the owning machine.
    /// This never sends HTTP, chooses an actor, or changes Git remote URLs.
    /// Returns whether it registered or changed a forge origin: that write
    /// changes `forge_origin_revision` and the reactor generation, and the
    /// origins a discovery already used.
    pub(crate) fn observe_forge_identity(
        &self, project: &str, direction: ForgeRemoteDirection, identity: &mut RepositoryIdentity,
    ) -> Result<bool> {
        let Some(provider) = identity.forge else { return Ok(false); };
        let origins = self.core().forge_origins()?;
        let origin = match identity.origin.as_ref().and_then(|id| origins.iter().find(|origin| origin.id == *id)) {
            Some(origin) => origin.clone(),
            None => {
                let web_url = identity.web_url.as_deref().ok_or_else(|| Failure::input(
                    "forge_origin_missing", "Configure an explicit web deployment for this forge remote.",
                ))?;
                origin_for_url(web_url, Some(provider), &origins).map_err(Failure::forge)?
                    .ok_or_else(|| Failure::input("forge_origin_missing", "This remote has no configured native forge origin."))?
            }
        };
        if identity.origin.as_ref().is_some_and(|id| *id != origin.id) || origin.provider != provider {
            return Err(Failure::conflict("forge_origin_changed", "The remote's native forge origin changed during discovery."));
        }
        let configured = self.configure_forge_origin(&origin)?;
        identity.origin = Some(origin.id.clone());
        let project = ProjectId::new(project);
        self.core().bind_forge_remote(&ForgeRemoteBinding {
            project_id: project.clone(), remote: identity.remote.clone(), direction,
            locator_key: identity.key.clone(), origin: origin.id, stable: identity.stable.clone(),
        })?;
        match direction {
            ForgeRemoteDirection::Fetch => self.core().enrich_forge_identity(&project, identity)?,
            ForgeRemoteDirection::Push => {
                if let Some(binding) = self.core().forge_remote_binding(&project, &identity.remote, direction, &identity.key)? {
                    identity.origin = Some(binding.origin.clone());
                    identity.stable = binding.stable.clone();
                    if let Some(id) = binding.stable
                        && let Some(repository) = self.core().forge_repository(&noli_ui_api::ForgeRepositoryRef { origin: binding.origin, id })? {
                        identity.path = repository.path;
                        identity.web_url = Some(repository.web_url);
                    }
                }
            }
        }
        Ok(configured)
    }

    /// Returns whether any observed identity registered or changed a forge origin.
    pub(crate) fn observe_forge_context(&self, project: &str, context: &mut noli_forge::ReviewContext) -> Result<bool> {
        let mut configured = self.observe_forge_identity(project, ForgeRemoteDirection::Fetch, &mut context.target)?;
        for candidate in &mut context.candidates {
            configured |= self.observe_forge_identity(project, ForgeRemoteDirection::Fetch, candidate)?;
        }
        configured |= self.observe_forge_identity(project, ForgeRemoteDirection::Push, &mut context.head)?;
        Ok(configured)
    }

    pub(crate) async fn discover_forge_repository(&self, project: &str, path: &str) -> Result<Option<RepositoryIdentity>> {
        let mut identity = noli_forge::repository_identity_checked(&self.runner(), path, &self.forge_origins()?)
            .await.map_err(Failure::forge)?;
        if let Some(identity) = identity.as_mut() {
            self.observe_forge_identity(project, ForgeRemoteDirection::Fetch, identity)?;
        }
        Ok(identity)
    }

    /// Production connects remotes through `forge_auto_connect`; fixtures select one explicitly.
    #[cfg(test)]
    pub(crate) async fn discover_forge_remote(
        &self, project: &str, path: &str, remote: &str, direction: ForgeRemoteDirection,
    ) -> Result<RepositoryIdentity> {
        let mut identity = noli_forge::identity_for_remote(
            &self.runner(), path, remote, matches!(direction, ForgeRemoteDirection::Push), &self.forge_origins()?,
        ).await.map_err(Failure::forge)?;
        self.observe_forge_identity(project, direction, &mut identity)?;
        Ok(identity)
    }

    pub(crate) async fn discover_forge_context(
        &self, project: Option<&str>, path: &str, branch: &str,
        target_remote: Option<&str>, head_remote: Option<&str>,
    ) -> Result<noli_forge::ReviewContext> {
        Ok(self.observe_review_context(project, path, branch, target_remote, head_remote).await?.0)
    }

    /// `discover_forge_context`, also reporting whether its own association
    /// writes registered or changed a forge origin.
    pub(crate) async fn observe_review_context(
        &self, project: Option<&str>, path: &str, branch: &str,
        target_remote: Option<&str>, head_remote: Option<&str>,
    ) -> Result<(noli_forge::ReviewContext, bool)> {
        let (origins, _) = self.forge_origins_snapshot().await?;
        let mut context = noli_forge::review_context_for_remotes(
            &self.runner(), path, branch, &origins, target_remote, head_remote,
        ).await.map_err(Failure::forge)?;
        let Some(project) = project else { return Ok((context, false)) };
        // Observation reads and records Core associations: keep it off async workers.
        let runtime = self.shared().ok_or_else(|| Failure::conflict("runtime_stopped", "Noli is shutting down."))?;
        let project = project.to_owned();
        tokio::task::spawn_blocking(move || { let configured = runtime.observe_forge_context(&project, &mut context)?; Ok((context, configured)) }).await
            .map_err(|_| Failure::internal("forge_context_observation", "Forge context observation failed."))?
    }

    pub(crate) fn require_forge_origin(&self, id: &ForgeOriginId) -> Result<ForgeOrigin> {
        self.core().forge_origin(id)?.ok_or_else(|| Failure::input("forge_origin_missing", "The native forge origin is no longer registered."))
    }

    /// Initial resolution uses the account explicitly selected in the connection flow.
    pub(crate) async fn resolve_forge_identity_for_account(
        &self, project: &str, direction: ForgeRemoteDirection, identity: &mut RepositoryIdentity,
        account: &ForgeAccountId, cancel: &CancellationToken,
    ) -> Result<ForgeRepository> {
        self.observe_forge_identity(project, direction, identity)?;
        let origin = identity.origin.as_ref().ok_or_else(|| Failure::input(
            "forge_origin_missing", "Choose a supported forge origin before connecting this repository.",
        ))?;
        let client = self.forge_accounts().client_for_origin(origin, account).await.map_err(Failure::forge)?;
        let probe = probe_origin(&client, cancel).await.map_err(Failure::forge)?;
        client.ensure_current().await.map_err(Failure::forge)?;
        self.core().put_forge_origin_probe(&probe, client.origin().revision)?;
        let selector = identity.stable.clone().map(RepositorySelector::Stable)
            .unwrap_or_else(|| RepositorySelector::Path(identity.path.clone()));
        let resolved = match resolve_repository(&client, selector.clone(), cancel).await {
            Ok(resolved) => resolved,
            Err(error) => return Err(Failure::forge(client.explain_repository_not_found(error, &selector, cancel).await)),
        };
        client.ensure_current().await.map_err(Failure::forge)?;
        self.store_forge_resolution(project, direction, identity, resolved, client.origin().revision)
    }

    /// Cached observations still require a current lease for the selected repository actor.
    pub(crate) async fn refresh_forge_identity(
        &self, project: &str, direction: ForgeRemoteDirection, identity: &mut RepositoryIdentity,
        force: bool, cancel: &CancellationToken,
    ) -> Result<ForgeRepository> {
        self.observe_forge_identity(project, direction, identity)?;
        let reference = identity.repository_ref().ok_or_else(|| Failure::forge(noli_forge::ForgeError::Auth(
            "Connect this repository to an explicit native forge account before requesting metadata.".into(),
        )))?;
        let client = self.forge_accounts().client_for_repository(&reference).await.map_err(Failure::forge)?;
        client.ensure_current().await.map_err(Failure::forge)?;
        if !force && let Some(cached) = self.core().forge_repository(&reference)?
            && crate::reactor::now_ms().checked_sub(cached.fetched_ms).is_some_and(|age| (0..300_000).contains(&age)) {
            return Ok(cached);
        }
        let probe_due = force || self.core().forge_origin_probe(&reference.origin)?.is_none_or(|probe|
            crate::reactor::now_ms().checked_sub(probe.checked_ms).is_none_or(|age| !(0..300_000).contains(&age)));
        if probe_due {
            let probe = probe_origin(&client, cancel).await.map_err(Failure::forge)?;
            client.ensure_current().await.map_err(Failure::forge)?;
            self.core().put_forge_origin_probe(&probe, client.origin().revision)?;
        }
        let resolved = resolve_repository(&client, RepositorySelector::Stable(reference.id), cancel).await.map_err(Failure::forge)?;
        client.ensure_current().await.map_err(Failure::forge)?;
        self.store_forge_resolution(project, direction, identity, resolved, client.origin().revision)
    }

    fn store_forge_resolution(
        &self, project: &str, direction: ForgeRemoteDirection, identity: &mut RepositoryIdentity,
        resolved: ResolvedRepository, origin_revision: u64,
    ) -> Result<ForgeRepository> {
        if identity.origin.as_ref() != Some(&resolved.repository.repository.origin)
            || identity.forge != Some(resolved.repository.repository.id.provider())
        {
            return Err(Failure::conflict("forge_identity_changed", "Native repository resolution returned a different origin or provider."));
        }
        let changed = self.core().put_forge_repository(&resolved.repository, resolved.upstream.as_ref(), origin_revision)?;
        let repository = self.core().forge_repository(&resolved.repository.repository)?.ok_or_else(|| Failure::conflict(
            "forge_identity_missing", "The resolved native repository is no longer available.",
        ))?;
        let rebound = self.core().bind_forge_remote(&ForgeRemoteBinding {
            project_id: ProjectId::new(project), remote: identity.remote.clone(), direction,
            locator_key: identity.key.clone(), origin: repository.repository.origin.clone(),
            stable: Some(repository.repository.id.clone()),
        })?;
        identity.stable = Some(repository.repository.id.clone());
        identity.path.clone_from(&repository.path);
        identity.web_url = Some(repository.web_url.clone());
        if changed || rebound {
            self.reactor.invalidate();
            self.reactor.wake();
        }
        Ok(repository)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod identity_runtime_smoke {
    use super::*;
    use std::{io::{BufRead, BufReader}, path::Path, process::{Child, Command, Stdio}, sync::Arc};
    use noli_core::{CommandId, DecidedEvent};
    use noli_ui_api::{ForgeCredentialScope, ForgeKind};
    use crate::runtime::{RuntimeConfig, ServerIdentity};

    const TLS_SERVER: &str = r#"
import http.server, json, pathlib, ssl, sys, threading, time, urllib.parse
cert, key, state_file, request_file = sys.argv[1:]
lock = threading.Lock()
class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def log_message(self, *args): pass
    def do_GET(self):
        with lock:
            with open(request_file, 'a') as out: out.write(self.path + '\n')
        status = 200
        path = urllib.parse.unquote(self.path)
        blocked = pathlib.Path(state_file).with_name('block-projects')
        if path.startswith('/api/v4/projects/') and blocked.exists():
            blocked.with_name('project-request-entered').touch()
            deadline = time.monotonic() + 10
            while blocked.exists() and time.monotonic() < deadline: time.sleep(0.01)
        if self.headers.get('Authorization') != 'Bearer identity-test-token':
            status, body = 401, {'message': 'Unauthorized'}
        elif path == '/api/v4/user': body = {'id': 7, 'username': 'identity-fixture'}
        elif path == '/api/v4/personal_access_tokens/self': body = {'id': 23, 'user_id': 7, 'active': True, 'revoked': False, 'scopes': ['api']}
        elif path in ('/api/v4/version', '/api/v4/metadata'): body = {'version': '18.6.0', 'enterprise': False}
        elif path.startswith('/api/v4/projects/'):
            wanted = path.removeprefix('/api/v4/projects/')
            state = json.loads(pathlib.Path(state_file).read_text())
            found = next(((id, value) for id, value in state.items() if wanted in (id, value)), None)
            if found:
                id, name = found
                base = 'https://127.0.0.1:' + str(self.server.server_port)
                body = {'id': int(id), 'path_with_namespace': name, 'web_url': base + '/' + name, 'default_branch': 'main'}
                if id == '38': body['forked_from_project'] = {'id': 4242, 'path_with_namespace': state['4242'], 'web_url': base + '/' + state['4242'], 'default_branch': 'main'}
            else: status, body = 404, {'message': 'Not found'}
        else: status, body = 404, {'message': 'Not found'}
        payload = json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(cert, key)
server.socket = context.wrap_socket(server.socket, server_side=True)
print(server.server_port, flush=True)
server.serve_forever()
"#;

    struct TlsFixture { child: Child, base: String }
    impl Drop for TlsFixture {
        fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
    }
    fn tls_fixture(root: &Path) -> TlsFixture {
        crate::tls_fixture::write_certificates(root, "Identity Fixture CA");
        std::fs::write(root.join("provider.json"), r#"{"4242":"Old/Repo","38":"User/Fork"}"#).unwrap();
        std::fs::write(root.join("requests.txt"), "").unwrap();
        let mut child = Command::new(crate::test_support::PYTHON).args(["-u", "-c", TLS_SERVER])
            .arg(root.join("cert.pem")).arg(root.join("key.pem"))
            .arg(root.join("provider.json")).arg(root.join("requests.txt"))
            .stdin(Stdio::null()).stdout(Stdio::piped()).spawn().expect("Python TLS fixture server");
        let mut port = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut port).unwrap();
        let port: u16 = port.trim().parse().expect("TLS fixture port");
        TlsFixture { child, base: format!("https://127.0.0.1:{port}") }
    }
    fn open_runtime(root: &Path) -> Arc<Runtime> {
        Runtime::with_factory(Arc::new(noli_core::Core::open(&root.join("runtime.sqlite")).unwrap()), RuntimeConfig {
            identity: ServerIdentity { server_id: "native-identity-fixture".into(), server_version: "fixture".into(), started_ms: 0 },
            data_dir: root.into(), host: noli_host::Host::local(),
            launcher: Arc::new(noli_adapter_omp::LocalLauncher { binary: Some("/nonexistent/native-identity-fixture".into()), path: None }),
            omp_path: None, secrets: Arc::new(crate::secrets::FileStore::new(root.join("secrets.json"))), live: Arc::new(|_, _| {}),
        }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap()
    }
    fn git(root: &Path, arguments: &[&str]) {
        assert!(Command::new("git").arg("-C").arg(root).args(arguments).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success());
    }
    fn requests(root: &Path) -> String { std::fs::read_to_string(root.join("requests.txt")).unwrap() }

    #[tokio::test]
    async fn real_runtime_native_identity_survives_transfer_replay_restart_and_revocation() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let tls = tls_fixture(root);
        let checkout = root.join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        git(&checkout, &["init", "--initial-branch=main"]);
        git(&checkout, &["remote", "add", "origin", &format!("{}/Old/Repo.git", tls.base)]);
        git(&checkout, &["remote", "set-url", "--push", "origin", &format!("{}/User/Fork.git", tls.base)]);
        let project = ProjectId::new("identity-project");
        let cancel = CancellationToken::new();
        let runtime = open_runtime(root);
        runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id: project.clone(), name: "Identity fixture".into(), path: checkout.display().to_string(), is_git: true, default_branch: Some("main".into()),
        }], vec![]).unwrap();
        let mut origin = noli_forge::origins::default_origin(ForgeKind::Gitlab, &tls.base).unwrap();
        let ca = std::fs::read(root.join("ca.pem")).unwrap();
        let policy = runtime.register_forge_ca_policy(&ca).unwrap();
        let text = std::str::from_utf8(&ca).unwrap();
        let reformatted = text.replace('\n', "\r\n");
        assert_eq!(runtime.register_forge_ca_policy(reformatted.as_bytes()).unwrap(), policy);
        assert_eq!(runtime.register_forge_ca_policy(format!("{text}\n{text}").as_bytes()).unwrap(), policy);
        assert_eq!(runtime.core().forge_ca_policy(&policy).unwrap().unwrap(), ca);
        origin.ca_policy = Some(policy);
        runtime.configure_forge_origin(&origin).unwrap();
        let account = runtime.forge_accounts().connect_token(&origin.id, zeroize::Zeroizing::new("identity-test-token".into()), ForgeCredentialScope::ThisMachine, &cancel).await.unwrap();
        let mut fetch = runtime.discover_forge_remote(project.as_str(), checkout.to_str().unwrap(), "origin", ForgeRemoteDirection::Fetch).await.unwrap();
        let mut historical = fetch.clone(); historical.origin = None; historical.stable = None;
        runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectRepositorySet { project_id: project.clone(), repository: Some(historical.clone()) }], vec![]).unwrap();
        let resolved = runtime.resolve_forge_identity_for_account(project.as_str(), ForgeRemoteDirection::Fetch, &mut fetch, &account.id, &cancel).await.unwrap();
        runtime.forge_accounts().bind_repository(&resolved.repository, &account.id).unwrap();
        let reference = resolved.repository.clone();
        let mut push = runtime.discover_forge_remote(project.as_str(), checkout.to_str().unwrap(), "origin", ForgeRemoteDirection::Push).await.unwrap();
        let fork = runtime.resolve_forge_identity_for_account(project.as_str(), ForgeRemoteDirection::Push, &mut push, &account.id, &cancel).await.unwrap();
        runtime.forge_accounts().bind_repository(&fork.repository, &account.id).unwrap();
        assert_ne!(fork.repository, reference);
        assert_eq!(fork.upstream, Some(reference.clone()));
        let probe = runtime.core().forge_origin_probe(&origin.id).unwrap().unwrap();
        assert_eq!(probe.version.as_deref(), Some("18.6.0"));
        let log = requests(root);
        assert_eq!(runtime.refresh_forge_identity(project.as_str(), ForgeRemoteDirection::Fetch, &mut fetch, false, &cancel).await.unwrap().repository, reference);
        assert_eq!(requests(root), log, "unchanged lookup must not send HTTP");

        std::fs::write(root.join("provider.json"), r#"{"4242":"Transferred/Sub/Renamed","38":"User/Fork"}"#).unwrap();
        let moved = runtime.refresh_forge_identity(project.as_str(), ForgeRemoteDirection::Fetch, &mut fetch, true, &cancel).await.unwrap();
        assert_eq!(moved.repository, reference);
        assert_eq!(moved.path, "Transferred/Sub/Renamed");
        assert!(requests(root)[log.len()..].contains("/api/v4/projects/4242"));
        assert!(!requests(root)[log.len()..].contains("projects/Old"));
        let generation = runtime.reactor.observation_generation();
        let revision = runtime.core().project(&project).unwrap().revision;
        runtime.refresh_forge_identity(project.as_str(), ForgeRemoteDirection::Fetch, &mut fetch, true, &cancel).await.unwrap();
        assert_eq!(runtime.reactor.observation_generation(), generation, "probe/observation age must not invalidate unchanged context");
        assert_eq!(runtime.core().project(&project).unwrap().revision, revision);
        assert_eq!(runtime.core().project(&project).unwrap().repository, Some(fetch.clone()));
        let stored_history = || {
            rusqlite::Connection::open_with_flags(root.join("runtime.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
                .query_row("SELECT repository FROM project_forge WHERE project_id = ?1", [project.as_str()], |row| row.get::<_, String>(0)).unwrap()
        };
        assert_eq!(stored_history(), serde_json::to_string(&historical).unwrap());
        runtime.core().rebuild_projections().unwrap();
        drop(runtime);

        let restarted = open_runtime(root);
        let mut current = restarted.discover_forge_remote(project.as_str(), checkout.to_str().unwrap(), "origin", ForgeRemoteDirection::Fetch).await.unwrap();
        assert_eq!(current.path, "Transferred/Sub/Renamed");
        assert_eq!(current.repository_ref(), Some(reference.clone()));
        let log = requests(root);
        restarted.refresh_forge_identity(project.as_str(), ForgeRemoteDirection::Fetch, &mut current, false, &cancel).await.unwrap();
        assert_eq!(requests(root), log, "restart retains the fresh stable association without another lookup");
        assert_eq!(restarted.core().project(&project).unwrap().repository, Some(current.clone()));
        assert_eq!(stored_history(), serde_json::to_string(&historical).unwrap());
        restarted.forge_accounts().logout(&account.id).await.unwrap();
        assert!(restarted.refresh_forge_identity(project.as_str(), ForgeRemoteDirection::Fetch, &mut current, false, &cancel).await.is_err());
        assert_eq!(requests(root), log, "revoked actor cannot use a cached observation or send a request");
        assert!(restarted.core().forge_repository(&reference).unwrap().is_some(), "durable identity is not disposable account cache");
        println!("native Runtime TLS fixture: explicit account; fetch4242/fork38; stable transfer; no age-only invalidation; projection replay/restart; cached reads; revocation denied");
    }

    /// Projects connect from their own remotes: no manual mapping, no explicit account choice.
    #[tokio::test]
    async fn projects_connect_automatically_from_remotes_and_existing_accounts() {
        use noli_ui_api::ForgeProjectConnectionStatus as Status;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let tls = tls_fixture(root);
        let checkout = root.join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        git(&checkout, &["init", "--initial-branch=main"]);
        git(&checkout, &["remote", "add", "origin", &format!("{}/Old/Repo.git", tls.base)]);
        git(&checkout, &["remote", "set-url", "--push", "origin", &format!("{}/User/Fork.git", tls.base)]);
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        git(&elsewhere, &["init", "--initial-branch=main"]);
        git(&elsewhere, &["remote", "add", "origin", "https://git.unconfigured.invalid/team/tool.git"]);
        let runtime = open_runtime(root);
        let project = ProjectId::new("auto-project");
        let unknown = ProjectId::new("unknown-host-project");
        runtime.core().apply(None, &CommandId::generate(), vec![
            DecidedEvent::ProjectAdded { project_id: project.clone(), name: "Auto".into(), path: checkout.display().to_string(), is_git: true, default_branch: Some("main".into()) },
            DecidedEvent::ProjectAdded { project_id: unknown.clone(), name: "Unknown".into(), path: elsewhere.display().to_string(), is_git: true, default_branch: Some("main".into()) },
        ], vec![]).unwrap();
        let mut origin = noli_forge::origins::default_origin(ForgeKind::Gitlab, &tls.base).unwrap();
        origin.ca_policy = Some(runtime.register_forge_ca_policy(&std::fs::read(root.join("ca.pem")).unwrap()).unwrap());
        runtime.configure_forge_origin(&origin).unwrap();
        let status = |connections: &[noli_ui_api::ForgeProjectConnection], id: &ProjectId| connections.iter()
            .find(|connection| connection.project_id == id.as_str()).unwrap().clone();

        let waiting = runtime.forge_project_connections(false).await.unwrap();
        assert_eq!(status(&waiting, &project).status, Status::NeedsAccount);
        assert_eq!(status(&waiting, &project).origin, Some(origin.id.clone()));
        assert_eq!(status(&waiting, &unknown).status, Status::UnknownHost);
        assert_eq!(status(&waiting, &unknown).host.as_deref(), Some("git.unconfigured.invalid"));
        assert_eq!(requests(root), "", "without an account no provider request is sent");

        let account = runtime.forge_accounts().connect_token(&origin.id, zeroize::Zeroizing::new("identity-test-token".into()), ForgeCredentialScope::ThisMachine, &CancellationToken::new()).await.unwrap();
        let connected = runtime.forge_project_connections(false).await.unwrap();
        let parent = noli_ui_api::ForgeRepositoryRef { origin: origin.id.clone(), id: noli_ui_api::StableRepositoryId::Gitlab { project_id: "4242".into() } };
        let fork = noli_ui_api::ForgeRepositoryRef { origin: origin.id.clone(), id: noli_ui_api::StableRepositoryId::Gitlab { project_id: "38".into() } };
        assert_eq!(status(&connected, &project).status, Status::Connected { repository: parent.clone(), account: account.id.clone() });
        assert_eq!(runtime.core().forge_actor_binding(&parent).unwrap().unwrap().account, account.id, "the fetch repository gets an acting account");
        assert_eq!(runtime.core().forge_actor_binding(&fork).unwrap().unwrap().account, account.id, "the push fork uses the same account");
        assert_eq!(runtime.reconcile_project(project.as_str(), true).await.unwrap().repository.unwrap().stable, Some(parent.id.clone()),
            "the project's repository view carries the resolved stable identity");
        let push = noli_forge::identity_for_remote(&runtime.runner(), checkout.to_str().unwrap(), "origin", true, &runtime.forge_origins().unwrap()).await.unwrap();
        assert_eq!(runtime.core().forge_remote_binding(&project, "origin", ForgeRemoteDirection::Push, &push.key).unwrap().unwrap().stable, Some(fork.id.clone()));
        // Reconcile above can schedule a background sweep. While it holds the
        // project's claim, a direct call reports that sweep's last observed
        // connection, so let it finish before asserting fresh statuses.
        runtime.forge_auto_connect_settled().await;
        let log = requests(root);
        runtime.forge_project_connections(false).await.unwrap();
        let refreshed = runtime.forge_project_connections(true).await.unwrap();
        assert_eq!(requests(root), log, "a connected project is re-checked from stored associations without provider requests");
        assert_eq!(status(&refreshed, &project).status, status(&connected, &project).status);

        let ready = runtime.core().forge_account(&account.id).unwrap().unwrap();
        let mut signed_out = ready.clone(); signed_out.state = noli_ui_api::ForgeAccountState::NeedsSignIn; signed_out.authorization_generation += 1;
        assert!(runtime.core().compare_exchange_forge_account(Some(&ready), &signed_out).unwrap());
        runtime.forge_auto_connect_settled().await;
        let waiting_sign_in = runtime.forge_project_connections(false).await.unwrap();
        assert!(matches!(&status(&waiting_sign_in, &project).status, Status::Unavailable { message } if message.contains("Sign in to identity-fixture again")),
            "a selected account awaiting sign-in is not reported as connected");
        assert_eq!(runtime.core().forge_actor_binding(&parent).unwrap().unwrap().account, account.id, "the selection is kept for after sign-in");
        assert_eq!(requests(root), log, "an account awaiting sign-in sends no request");

        runtime.forge_accounts().logout(&account.id).await.unwrap();
        runtime.forge_auto_connect_settled().await;
        let revoked = runtime.forge_project_connections(false).await.unwrap();
        assert_eq!(status(&revoked, &project).status, Status::NeedsAccount, "a disconnected account no longer counts as connected");
        assert_eq!(requests(root), log, "a revoked account sends no request");
    }

    #[tokio::test]
    async fn forge_auto_connect_does_not_lock_out_concurrent_connect_during_http() {
        use noli_ui_api::ForgeProjectConnectionStatus as Status;
        use tokio::time::{Duration, timeout};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let tls = tls_fixture(root);
        let checkout = root.join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        git(&checkout, &["init", "--initial-branch=main"]);
        git(&checkout, &["remote", "add", "origin", &format!("{}/Old/Repo.git", tls.base)]);
        let runtime = open_runtime(root);
        let project = ProjectId::new("slow-auto-project");
        runtime.core().apply(None, &CommandId::generate(), vec![DecidedEvent::ProjectAdded {
            project_id: project.clone(), name: "Slow auto".into(), path: checkout.display().to_string(), is_git: true, default_branch: Some("main".into()),
        }], vec![]).unwrap();
        let mut origin = noli_forge::origins::default_origin(ForgeKind::Gitlab, &tls.base).unwrap();
        origin.ca_policy = Some(runtime.register_forge_ca_policy(&std::fs::read(root.join("ca.pem")).unwrap()).unwrap());
        runtime.configure_forge_origin(&origin).unwrap();
        runtime.forge_accounts().connect_token(&origin.id, zeroize::Zeroizing::new("identity-test-token".into()), ForgeCredentialScope::ThisMachine, &CancellationToken::new()).await.unwrap();
        std::fs::write(root.join("block-projects"), "").unwrap();
        let first = tokio::spawn({ let runtime = runtime.clone(); async move { runtime.forge_project_connections(false).await } });
        timeout(Duration::from_secs(5), async {
            while !root.join("project-request-entered").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.expect("provider request entered");
        let concurrent = timeout(Duration::from_millis(250), runtime.forge_project_connections(true)).await
            .expect("a slow provider must not block a concurrent connection sweep").unwrap();
        assert_eq!(concurrent.len(), 1);
        assert!(matches!(&concurrent[0].status, Status::Unavailable { message } if message.contains("in progress")));
        std::fs::remove_file(root.join("block-projects")).unwrap();
        let connected = timeout(Duration::from_secs(5), first).await.unwrap().unwrap().unwrap();
        assert!(matches!(connected[0].status, Status::Connected { .. }));
        assert_eq!(runtime.forge_project_connections(false).await.unwrap(), connected);
    }
}
