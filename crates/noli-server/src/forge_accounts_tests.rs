use super::*;
use noli_forge::transport::TransportConfig;
use crate::secrets::{FileStore, SecretError};

#[test]
fn installation_repair_metadata_uses_only_verified_origin_and_identity() {
    let origin=noli_forge::origins::default_origin(ForgeKind::Github,"https://github.com").unwrap();
    let item=serde_json::json!({"html_url":"https://github.com/organizations/acme/settings/installations/17","app_slug":"verified-app","repository_selection":"selected","permissions":{"issues":"write","metadata":"read","secret":"provider-secret-not-permission"}});
    let metadata=github_installation_metadata(&origin,&item,"17".into());
    assert_eq!(metadata.configure_url.as_deref(),Some("https://github.com/organizations/acme/settings/installations/17"));
    assert_eq!(metadata.app_slug.as_deref(),Some("verified-app"));
    assert_eq!(metadata.repository_selection.as_deref(),Some("selected"));
    assert_eq!(metadata.permissions.len(),2);
    for url in ["https://evil.example/settings/installations/17","https://github.com/settings/installations/18","https://user:secret@github.com/settings/installations/17","https://github.com/settings/installations/17?token=secret","https://github.com/settings/installations/17#secret","http://github.com/settings/installations/17","https://github.com/apps/guessed-app/installations/new"] {
        let item=serde_json::json!({"html_url":url});
        assert!(github_installation_metadata(&origin,&item,"17".into()).configure_url.is_none(),"{url}");
    }
    let unavailable=github_installation_metadata(&origin,&serde_json::json!({}),"17".into());
    assert!(unavailable.configure_url.is_none()); assert!(unavailable.app_slug.is_none());
    assert!(unavailable.permissions.is_empty());
}

#[test]
fn historical_native_accounts_have_no_invented_installation_metadata() {
    let origin=noli_forge::origins::default_origin(ForgeKind::Github,"https://github.com").unwrap();
    let original=account(&origin);
    let mut historical=serde_json::to_value(&original).unwrap();
    for field in ["installation_access","app_install_url"] { historical.as_object_mut().unwrap().remove(field); }
    let decoded:NativeForgeAccount=serde_json::from_value(historical).unwrap();
    assert_eq!(decoded,original); assert!(decoded.installation_access.is_empty()); assert!(decoded.app_install_url.is_none());
}

/// Answers GitHub REST reads from canned pages keyed by path, linking each page to
/// the next like GitHub, and records `path` (`path?page=N` after the first page).
struct InstallationFixture { origin: ForgeOrigin, pages: BTreeMap<String, Vec<serde_json::Value>>, paths: Mutex<Vec<String>> }
impl ForgeRequester for InstallationFixture {
    fn origin(&self) -> &ForgeOrigin { &self.origin }
    async fn request(&self, request: ApiRequest, _: &CancellationToken) -> Result<ApiResponse> {
        let (path, _, _): (String, serde_json::Value, serde_json::Value) = serde_json::from_str(&request.rest_read_cache_key().unwrap()).unwrap();
        let page: usize = request.query.iter().find(|(key, _)| key == "page").map_or(1, |(_, value)| value.parse().unwrap());
        self.paths.lock().push(if page == 1 { path.clone() } else { format!("{path}?page={page}") });
        let pages = self.pages.get(&path).ok_or_else(|| ForgeError::NotFound(format!("fixture has no {path}")))?;
        let mut headers = reqwest::header::HeaderMap::new();
        if page < pages.len() { headers.insert("link", format!("<?per_page=100&page={}>; rel=\"next\"", page + 1).parse().unwrap()); }
        Ok(ApiResponse { status: 200, headers, body: noli_forge::transport::ApiBody::Bytes(serde_json::to_vec(&pages[page - 1]).unwrap()), validators: Default::default(), truncation: None })
    }
}
fn paged_fixture(pages: Vec<(&str, Vec<serde_json::Value>)>) -> InstallationFixture {
    InstallationFixture { origin: noli_forge::origins::default_origin(ForgeKind::Github, "https://github.com").unwrap(),
        pages: pages.into_iter().map(|(path, pages)| (path.to_owned(), pages)).collect(), paths: Mutex::default() }
}
fn installation_fixture(bodies: &[(&str, serde_json::Value)]) -> InstallationFixture {
    paged_fixture(bodies.iter().map(|(path, body)| (*path, vec![body.clone()])).collect())
}

#[tokio::test]
async fn github_app_reach_shares_one_page_budget_across_discovery_and_listings() {
    let installations = |id: u64| serde_json::json!({"installations":[{"id":id,"app_id":167,"app_slug":"noli-tasks"}]});
    let repositories = |name: &str| serde_json::json!({"repositories":[{"id":1,"full_name":name}]});
    let fixture = || paged_fixture(vec![
        ("user/installations", vec![installations(1), installations(2)]),
        ("user/installations/1/repositories", vec![repositories("a/one"), repositories("a/two"), repositories("a/three")]),
        ("user/installations/2/repositories", vec![repositories("b/one")]),
    ]);
    let hidden = noli_forge::origins::RepositorySelector::Path("a/hidden".into());
    let cancel = CancellationToken::new();
    // Discovery alone exceeds the budget.
    let short = fixture();
    assert_eq!(github_app_reach(&short, &hidden, 1, &cancel).await.unwrap(), None);
    assert_eq!(*short.paths.lock(), ["user/installations"]);
    // Discovery spends two pages, leaving two of installation 1's three listing pages.
    let listing = fixture();
    assert_eq!(github_app_reach(&listing, &hidden, 4, &cancel).await.unwrap(), None);
    assert_eq!(*listing.paths.lock(), ["user/installations", "user/installations?page=2", "user/installations/1/repositories", "user/installations/1/repositories?page=2"]);
    // The budget runs out exactly between installations: the next listing is never requested.
    let between = fixture();
    assert_eq!(github_app_reach(&between, &hidden, 5, &cancel).await.unwrap(), None);
    assert_eq!(between.paths.lock().len(), 5);
    assert!(!between.paths.lock().iter().any(|path| path.starts_with("user/installations/2/")));
    // Six pages settle it.
    let complete = fixture();
    assert!(matches!(github_app_reach(&complete, &hidden, 6, &cancel).await.unwrap(), Some(GithubAppReach::NotGranted(_))));
    assert_eq!(complete.paths.lock().len(), 6);
    let found = fixture();
    assert_eq!(github_app_reach(&found, &noli_forge::origins::RepositorySelector::Path("A/Three".into()), 6, &cancel).await.unwrap(), Some(GithubAppReach::Granted("1".into())));
    assert_eq!(GITHUB_REACH_PAGES, 50);
}

#[tokio::test]
async fn github_app_without_installations_explains_hidden_repository_with_install_link() {
    let fixture = installation_fixture(&[("user/installations", serde_json::json!({"total_count":0,"installations":[]}))]);
    let selector = noli_forge::origins::RepositorySelector::Path("MelonSmasher/private-repo".into());
    let reach = github_app_reach(&fixture, &selector, GITHUB_REACH_PAGES, &CancellationToken::new()).await.unwrap();
    assert_eq!(reach, Some(GithubAppReach::NotInstalled));
    assert_eq!(*fixture.paths.lock(), ["user/installations"], "no repository listing without an installation");
    let bundled = github_app(&fixture.origin, Some(crate::noli_preferences::NOLI_GITHUB_CLIENT_ID), None);
    assert_eq!(bundled, GithubApp { name: "Noli Tasks".into(), install_url: Some("https://github.com/apps/noli-tasks/installations/new".into()) });
    for enrolled in [None, Some(&[][..])] {
        let error = github_app_access_error(&bundled, reach.as_ref().unwrap(), "MelonSmasher/private-repo", enrolled).unwrap();
        assert_eq!(error.code(), "forge_permission_denied", "distinct from a genuine forge_not_found");
        let message = error.to_string();
        assert!(message.starts_with("Noli Tasks isn't installed on any GitHub account"), "{message}");
        assert!(message.ends_with(" https://github.com/apps/noli-tasks/installations/new"), "{message}");
        assert!(message.contains("reconnect this account"), "{message}");
    }
    // A custom registration's slug is unknown until an installation reports it: no guessed link.
    let custom = github_app(&fixture.origin, Some("Iv1.custom-registration"), None);
    assert_eq!(custom.install_url, None);
    let message = github_app_access_error(&custom, &GithubAppReach::NotInstalled, "MelonSmasher/private-repo", None).unwrap().to_string();
    assert!(message.contains("from the app's GitHub settings") && !message.contains("https://"), "{message}");
}

#[tokio::test]
async fn github_app_repository_not_granted_links_installation_repository_access() {
    let installation = serde_json::json!({"id":41,"app_id":167,"app_slug":"noli-tasks","html_url":"https://github.com/settings/installations/41","repository_selection":"selected","permissions":{"issues":"write"}});
    let organization = serde_json::json!({"id":42,"app_id":167,"app_slug":"noli-tasks","html_url":"https://github.com/organizations/acme/settings/installations/42","repository_selection":"selected","permissions":{"issues":"write"}});
    let fixture = installation_fixture(&[
        ("user/installations", serde_json::json!({"total_count":2,"installations":[installation,organization]})),
        ("user/installations/41/repositories", serde_json::json!({"total_count":1,"repositories":[{"id":7,"full_name":"MelonSmasher/granted"}]})),
        ("user/installations/42/repositories", serde_json::json!({"total_count":1,"repositories":[{"id":8,"full_name":"acme/tools"}]})),
    ]);
    let cancel = CancellationToken::new();
    let hidden = noli_forge::origins::RepositorySelector::Path("MelonSmasher/private-repo".into());
    let Some(GithubAppReach::NotGranted(installations)) = github_app_reach(&fixture, &hidden, GITHUB_REACH_PAGES, &cancel).await.unwrap() else { panic!("expected an ungranted repository") };
    assert_eq!(*fixture.paths.lock(), ["user/installations", "user/installations/41/repositories", "user/installations/42/repositories"]);
    let app = github_app(&fixture.origin, None, installations.iter().find_map(|installation| installation.app_slug.as_deref()));
    let error = github_app_access_error(&app, &GithubAppReach::NotGranted(installations.clone()), "MelonSmasher/private-repo", None).unwrap();
    assert_eq!(error.code(), "forge_permission_denied");
    let message = error.to_string();
    assert!(message.starts_with("Noli Tasks is installed, but none of its installations grants access to MelonSmasher/private-repo."), "{message}");
    assert!(message.ends_with(" https://github.com/settings/installations/41 https://github.com/organizations/acme/settings/installations/42 https://github.com/apps/noli-tasks/installations/new"), "{message}");

    // A repository the installation lists is a genuine miss after a 404, case-insensitively by path or by stable ID.
    for selector in [noli_forge::origins::RepositorySelector::Path("melonsmasher/GRANTED".into()),
        noli_forge::origins::RepositorySelector::Stable(StableRepositoryId::Github { repository_id: "8".into(), node_id: "R_8".into() })] {
        let reach = github_app_reach(&fixture, &selector, GITHUB_REACH_PAGES, &cancel).await.unwrap().unwrap();
        assert!(matches!(reach, GithubAppReach::Granted(_)), "{reach:?}");
        assert!(github_app_access_error(&app, &reach, "this repository", None).is_none());
    }
    // Admission with installations captured before this one was added asks for a reconnect.
    let reach = GithubAppReach::Granted("42".into());
    assert!(github_app_access_error(&app, &reach, "this repository", Some(&["42".to_owned()])).is_none());
    let stale = github_app_access_error(&app, &reach, "this repository", Some(&["41".to_owned()])).unwrap().to_string();
    assert!(stale.contains("after this account signed in. Reconnect this account"), "{stale}");
}

#[test]
fn github_app_install_page_needs_a_known_slug() {
    let enterprise = noli_forge::origins::default_origin(ForgeKind::Github, "https://ghe.example.com").unwrap();
    // The bundled registration exists only on github.com.
    assert_eq!(github_app(&enterprise, Some(crate::noli_preferences::NOLI_GITHUB_CLIENT_ID), None).install_url, None);
    let reported = github_app(&enterprise, None, Some("acme-tasks"));
    assert_eq!(reported, GithubApp { name: "The acme-tasks GitHub App".into(), install_url: Some("https://ghe.example.com/apps/acme-tasks/installations/new".into()) });
}

#[derive(Debug)]
struct StorePause {
    entered: Arc<tokio::sync::Notify>,
    release: std::sync::mpsc::Receiver<()>,
}
impl StorePause {
    fn wait(self) -> std::result::Result<(), SecretError> {
        self.entered.notify_one();
        // Held until the test releases it or drops the sender. A deadline here
        // would let the store proceed on its own while the test still relies
        // on the hold, which on a loaded machine changes the outcome (#274).
        self.release.recv().map_err(|_| SecretError("SecretStore race barrier stopped".into()))
    }
}
#[derive(Debug)]
struct PausedSecretStore {
    inner: FileStore,
    read: Mutex<Option<StorePause>>,
    cas: Mutex<Option<StorePause>>,
}
impl PausedSecretStore {
    fn new(path: std::path::PathBuf) -> Self { Self { inner: FileStore::new(path), read: Mutex::default(), cas: Mutex::default() } }
    fn pause(slot: &Mutex<Option<StorePause>>) -> (Arc<tokio::sync::Notify>, std::sync::mpsc::Sender<()>) {
        let entered = Arc::new(tokio::sync::Notify::new());
        let (release, receiver) = std::sync::mpsc::channel();
        *slot.lock() = Some(StorePause { entered: entered.clone(), release: receiver });
        (entered, release)
    }
}
impl SecretStore for PausedSecretStore {
    fn get(&self, key: &str) -> std::result::Result<Option<String>, SecretError> {
        let pause = self.read.lock().take();
        if let Some(pause) = pause { pause.wait()?; }
        self.inner.get(key)
    }
    fn set(&self, key: &str, value: &str) -> std::result::Result<(), SecretError> { self.inner.set(key, value) }
    fn delete(&self, key: &str) -> std::result::Result<(), SecretError> { self.inner.delete(key) }
    fn compare_exchange(&self, key: &str, expected: Option<&str>, replacement: Option<&str>) -> std::result::Result<bool, SecretError> {
        let result = self.inner.compare_exchange(key, expected, replacement);
        let pause = self.cas.lock().take();
        if let Some(pause) = pause { pause.wait()?; }
        result
    }
    fn info(&self) -> SecretStoreInfo { self.inner.info() }
}

fn origin() -> ForgeOrigin {
    ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId("https://git.example".into()), provider: ForgeKind::Gitlab,
        web_base:"https://git.example".into(),rest_base:"https://git.example/api/v4".into(),graphql_base:Some("https://git.example/api/graphql".into()),ca_policy:None,revision:1 }
}
fn account(origin: &ForgeOrigin) -> NativeForgeAccount {
    NativeForgeAccount { id:ForgeAccountId(uuid::Uuid::new_v4().to_string()),origin:origin.id.clone(),user_id:"17".into(),login:"actor".into(),method:ForgeAuthMethod::ScopedToken,
        scopes:vec![],installations:vec![],verified_ms:1,scope:ForgeCredentialScope::ThisMachine,state:ForgeAccountState::Ready,source_machine:None,authorization_generation:1, installation_access: Vec::new(), app_install_url: None }
}

#[test]
fn ingress_is_redacted_ephemeral_and_defaults_to_fleet() {
    let value = serde_json::json!({"op":"connect_token","origin":"https://git.example","token":"never-in-receipts-canary"});
    let request: ForgeAccountsRequest = serde_json::from_value(value).unwrap();
    assert!(matches!(&request,ForgeAccountsRequest::ConnectToken {scope:ForgeCredentialScope::Fleet,..}));
    assert_eq!(request.meta().effect,Effect::Ephemeral);
    assert_eq!(request.meta().scope,Scope::Admin);
    assert!(!format!("{request:?}").contains("never-in-receipts-canary"));
    let reconnect: ForgeAccountsRequest = serde_json::from_value(serde_json::json!({"op":"reconnect_token","account":"actor","token":"never-in-receipts-canary"})).unwrap();
    assert_eq!(reconnect.meta().effect,Effect::Ephemeral);
    assert!(!format!("{reconnect:?}").contains("never-in-receipts-canary"));
    let secret = ForgeSecret { access:Zeroizing::new("access-canary".into()),refresh:Some(Zeroizing::new("refresh-canary".into())),expires_ms:Some(1),issued_ms:None,refresh_expires_ms:None,grant:Some(ForgeGrant::GitlabPkce),public_client_id:Some("public-app".into()),redirect_uri:Some("http://127.0.0.1:12345/callback".into()),revision:7,refresh_pending:true,gitlab_scopes_verified:false };
    assert!(!format!("{secret:?}").contains("canary"));
    let decoded = ForgeSecret::decode(&secret.encode().unwrap()).unwrap();
    assert_eq!(decoded.revision,7);
    assert!(decoded.refresh_pending);
}

#[tokio::test]
async fn actor_binding_and_origin_fences_survive_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.db");
    let core = Arc::new(Core::open(&path).unwrap());
    let origin = origin(); core.put_forge_origin(&origin).unwrap();
    let a = account(&origin); let mut b = account(&origin); b.user_id = "18".into();
    assert!(core.compare_exchange_forge_account(None,&a).unwrap());
    assert!(core.compare_exchange_forge_account(None,&b).unwrap());
    let cache = Arc::new(ForgeResourceCache::open(directory.path()).unwrap());
    let secrets = Arc::new(crate::secrets::FileStore::new(directory.path().join("secrets.json")));
    let service = ForgeAccounts::new(core.clone(),secrets,NativeTransport::new(TransportConfig::default()).unwrap(),cache);
    let repository = ForgeRepositoryRef {origin:origin.id.clone(),id:StableRepositoryId::Gitlab {project_id:"123".into()}};
    assert!(service.client_for_repository(&repository).await.is_err());
    let first = service.bind_repository(&repository,&a.id).unwrap();
    let client = service.client_for_repository(&repository).await.unwrap();
    let same = service.bind_repository(&repository,&a.id).unwrap();
    assert_eq!(first.generation,same.generation);
    client.ensure_current().await.expect("unchanged binding remains authorized");
    let second = service.bind_repository(&repository,&b.id).unwrap();
    assert!(second.generation > first.generation);
    assert!(client.ensure_current().await.is_err());
    let live = service.client_for_repository(&repository).await.unwrap();
    let mut changed = origin.clone(); changed.revision += 1;
    core.put_forge_origin(&changed).unwrap(); service.origin_changed(&origin.id);
    assert!(live.ensure_current().await.is_err());
    let reopened = Core::open(&path).unwrap();
    assert_eq!(reopened.forge_actor_binding(&repository).unwrap(),Some(second));
    let mut revoked = b.clone(); revoked.state = ForgeAccountState::Revoked; revoked.authorization_generation += 1;
    assert!(reopened.compare_exchange_forge_account(Some(&b),&revoked).unwrap());
    assert!(!reopened.compare_exchange_forge_account(Some(&b),&b).unwrap());
    let mut stale = revoked.clone(); stale.state = ForgeAccountState::Ready;
    assert!(reopened.compare_exchange_forge_account(Some(&revoked),&stale).is_err());
    stale.authorization_generation += 1;
    assert!(reopened.compare_exchange_forge_account(Some(&revoked),&stale).unwrap());
}

/// Automatic selection never overrides an explicit choice made in the meantime,
/// but does replace a selection whose account was disconnected.
#[tokio::test]
async fn automatic_actor_selection_keeps_explicit_choices_and_replaces_disconnected_ones() {
    let directory = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open(&directory.path().join("state.db")).unwrap());
    let origin = origin(); core.put_forge_origin(&origin).unwrap();
    let a = account(&origin); let mut b = account(&origin); b.user_id = "18".into();
    assert!(core.compare_exchange_forge_account(None,&a).unwrap());
    assert!(core.compare_exchange_forge_account(None,&b).unwrap());
    let cache = Arc::new(ForgeResourceCache::open(directory.path()).unwrap());
    let secrets = Arc::new(crate::secrets::FileStore::new(directory.path().join("secrets.json")));
    let service = ForgeAccounts::new(core.clone(),secrets,NativeTransport::new(TransportConfig::default()).unwrap(),cache);
    let repository = ForgeRepositoryRef {origin:origin.id.clone(),id:StableRepositoryId::Gitlab {project_id:"123".into()}};
    let automatic = service.bind_repository_if_unselected(&repository,&a.id).unwrap().expect("an unselected repository is bound");
    assert_eq!(automatic.account,a.id);
    let explicit = service.bind_repository(&repository,&b.id).unwrap();
    assert!(service.bind_repository_if_unselected(&repository,&a.id).unwrap().is_none(), "a concurrent explicit choice is kept");
    assert_eq!(core.forge_actor_binding(&repository).unwrap(),Some(explicit.clone()));
    let mut signed_out = b.clone(); signed_out.state = ForgeAccountState::NeedsSignIn; signed_out.authorization_generation += 1;
    assert!(core.compare_exchange_forge_account(Some(&b),&signed_out).unwrap());
    assert!(service.bind_repository_if_unselected(&repository,&a.id).unwrap().is_none(), "an account awaiting sign-in stays selected");
    let mut revoked = signed_out.clone(); revoked.state = ForgeAccountState::Revoked; revoked.authorization_generation += 1;
    assert!(core.compare_exchange_forge_account(Some(&signed_out),&revoked).unwrap());
    let replaced = service.bind_repository_if_unselected(&repository,&a.id).unwrap().expect("a disconnected selection is replaced");
    assert_eq!(replaced.account,a.id);
    assert!(replaced.generation > explicit.generation);
}

#[test]
fn graphql_partial_permissions_are_not_reported_as_supported() {
    let response = ApiResponse {status:200,headers:Default::default(),body:noli_forge::transport::ApiBody::Bytes(serde_json::to_vec(&serde_json::json!({"data":{"viewer":{"login":"actor"}},"errors":[{"type":"INSUFFICIENT_SCOPES","message":"untrusted-upstream-canary"}]})).unwrap()),validators:Default::default(),truncation:None};
    let state = capability(Ok(response),Some("/data/viewer"));
    assert!(matches!(state,ForgeAccountCapabilityState::PermissionDenied {..}));
    assert!(!serde_json::to_string(&state).unwrap().contains("untrusted-upstream-canary"));
    let response = ApiResponse {status:200,headers:Default::default(),body:noli_forge::transport::ApiBody::Bytes(b"{\"data\":null}".to_vec()),validators:Default::default(),truncation:None};
    assert!(matches!(capability(Ok(response),Some("/data/node/projectsV2")),ForgeAccountCapabilityState::Unknown {..}));
    let response = ApiResponse {status:200,headers:Default::default(),body:noli_forge::transport::ApiBody::Bytes(b"{\"data\":{\"node\":null}}".to_vec()),validators:Default::default(),truncation:None};
    assert!(matches!(capability(Ok(response),Some("/data/node/projectsV2")),ForgeAccountCapabilityState::Unknown {..}));
}

#[tokio::test]
async fn authentication_rejection_fences_only_the_dispatched_revision() {
    let directory = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::open(&directory.path().join("state.db")).unwrap());
    let origin = origin();
    core.put_forge_origin(&origin).unwrap();
    let account = account(&origin);
    assert!(core.compare_exchange_forge_account(None, &account).unwrap());
    let service = ForgeAccounts::new(core.clone(), Arc::new(crate::secrets::FileStore::new(directory.path().join("secrets.json"))), NativeTransport::new(TransportConfig::default()).unwrap(), Arc::new(ForgeResourceCache::open(directory.path()).unwrap()));
    let secret = ForgeSecret { revision: 2, ..ForgeSecret::scoped(Zeroizing::new("rejection-canary".into())) };
    assert!(service.cas_secret(&account.id, None, Some(secret.encode().unwrap())).await.unwrap());
    let client = service.client_for_origin(&origin.id, &account.id).await.unwrap();
    service.authentication_rejected(&client, 1).await.unwrap();
    client.ensure_current().await.expect("a superseded token cannot fence its replacement");
    service.authentication_rejected(&client, 2).await.unwrap();
    assert!(client.ensure_current().await.is_err());
    assert!(service.client_for_origin(&origin.id, &account.id).await.is_err());
    let current = core.forge_account(&account.id).unwrap().unwrap();
    assert_eq!(current.state, ForgeAccountState::NeedsSignIn);
    assert_eq!(current.authorization_generation, account.authorization_generation + 1);
}

#[tokio::test]
async fn connection_authority_loss_during_secret_cas_never_installs_stale_credentials() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = [0; 4096];
                let count = stream.read(&mut request).await.unwrap();
                let body = if String::from_utf8_lossy(&request[..count]).starts_with("GET /api/v4/personal_access_tokens/self ") {
                    r#"{"id":71,"user_id":17,"active":true,"revoked":false,"scopes":["api"]}"#
                } else { r#"{"id":17,"username":"actor"}"# };
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            });
        }
    });
    for (reconnect, change) in [(false, "origin"), (false, "trust"), (false, "cancel"), (true, "origin"), (true, "trust"), (true, "cancel"), (true, "activation")] {
        let directory = tempfile::tempdir().unwrap();
        let core = Arc::new(Core::open(&directory.path().join("state.db")).unwrap());
        let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(base.clone()), provider: ForgeKind::Gitlab, web_base: base.clone(), rest_base: format!("{base}/api/v4"), graphql_base: None, ca_policy: None, revision: 1 };
        core.put_forge_origin(&origin).unwrap();
        let secrets = Arc::new(PausedSecretStore::new(directory.path().join("secrets.json")));
        let transport = NativeTransport::new(TransportConfig { allow_loopback_http: true, ..Default::default() }).unwrap();
        let service = ForgeAccounts::new(core.clone(), secrets.clone(), transport, Arc::new(ForgeResourceCache::open(directory.path()).unwrap()));
        let previous = if reconnect { Some(service.connect_token(&origin.id, Zeroizing::new("connect-original-canary".into()), ForgeCredentialScope::ThisMachine, &CancellationToken::new()).await.unwrap()) } else { None };
        let mut expected_account = previous.clone(); let mut expected_token = "connect-original-canary";
        let cancel = CancellationToken::new(); let request_cancel = cancel.clone();
        let (entered, release) = PausedSecretStore::pause(&secrets.cas);
        let pending_service = service.clone(); let previous_id = previous.as_ref().map(|account| account.id.clone()); let id = origin.id.clone();
        let pending = tokio::spawn(async move {
            let token = Zeroizing::new("connect-stale-canary".into());
            match previous_id {
                Some(account) => pending_service.reconnect_token(&account, token, &request_cancel).await,
                None => pending_service.connect_token(&id, token, ForgeCredentialScope::ThisMachine, &request_cancel).await,
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified()).await.unwrap();
        if change == "cancel" || change == "activation" {
            cancel.cancel();
            if change == "activation" {
                let old = previous.as_ref().unwrap(); let mut newer = old.clone(); newer.authorization_generation += 2;
                core.compare_exchange_forge_account(Some(old), &newer).unwrap();
                expected_account = Some(newer); expected_token = "connect-stale-canary";
            }
        } else {
            let mut changed = origin.clone(); changed.revision += 1;
            if change == "trust" {
                let pem = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap().cert.pem();
                let trust = CaTrust::from_pem(pem.as_bytes()).unwrap();
                core.put_forge_ca_policy(&trust.policy_ref(), pem.as_bytes()).unwrap();
                changed.ca_policy = Some(trust.policy_ref());
            } else { changed.graphql_base = Some(format!("{base}/new/graphql")); }
            core.put_forge_origin(&changed).unwrap();
        }
        // Deliberately omit the cancellation hook: the transactional snapshot must fence the write itself.
        release.send(()).unwrap();
        assert!(pending.await.unwrap().is_err());
        if let Some(expected) = expected_account {
            assert_eq!(core.forge_account(&expected.id).unwrap(), Some(expected.clone()));
            assert!(service.read_secret(&expected.id).await.unwrap().1.access.as_str() == expected_token);
        } else {
            assert!(core.forge_accounts().unwrap().is_empty());
            let stored: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(directory.path().join("secrets.json")).unwrap()).unwrap();
            assert_eq!(stored, serde_json::json!({}));
        }
    }
    server.abort();
}

#[tokio::test]
async fn stale_rejection_does_not_demote_after_awaited_origin_trust_or_binding_change() {
    for change in ["origin", "trust", "binding"] {
        let directory = tempfile::tempdir().unwrap();
        let core = Arc::new(Core::open(&directory.path().join("state.db")).unwrap());
        let origin = origin(); core.put_forge_origin(&origin).unwrap();
        let account = account(&origin); let mut other = account.clone(); other.id = ForgeAccountId(uuid::Uuid::new_v4().to_string()); other.user_id = "18".into();
        core.compare_exchange_forge_account(None, &account).unwrap(); core.compare_exchange_forge_account(None, &other).unwrap();
        let secrets = Arc::new(PausedSecretStore::new(directory.path().join("secrets.json")));
        let service = ForgeAccounts::new(core.clone(), secrets.clone(), NativeTransport::new(TransportConfig::default()).unwrap(), Arc::new(ForgeResourceCache::open(directory.path()).unwrap()));
        let secret = ForgeSecret::scoped(Zeroizing::new("held-rejection-canary".into()));
        service.cas_secret(&account.id, None, Some(secret.encode().unwrap())).await.unwrap();
        let repository = ForgeRepositoryRef { origin: origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "123".into() } };
        service.bind_repository(&repository, &account.id).unwrap();
        let client = service.client_for_repository(&repository).await.unwrap();
        let (entered, release) = PausedSecretStore::pause(&secrets.read);
        let pending_service = service.clone(); let pending_client = client.clone();
        let pending = tokio::spawn(async move { pending_service.authentication_rejected(&pending_client, 1).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified()).await.unwrap();
        if change == "binding" { core.bind_forge_actor(&repository, &other.id).unwrap(); }
        else {
            let mut changed = origin.clone(); changed.revision += 1;
            if change == "trust" {
                let pem = rcgen::generate_simple_self_signed(vec!["git.example".into()]).unwrap().cert.pem();
                let trust = CaTrust::from_pem(pem.as_bytes()).unwrap();
                core.put_forge_ca_policy(&trust.policy_ref(), pem.as_bytes()).unwrap(); changed.ca_policy = Some(trust.policy_ref());
            }
            core.put_forge_origin(&changed).unwrap();
        }
        let mut rejected = account.clone(); rejected.state = ForgeAccountState::NeedsSignIn; rejected.authorization_generation += 1;
        assert!(!core.compare_exchange_forge_account_authorized(Some(&account), &rejected, &client.origin, client.binding.as_ref()).unwrap());
        release.send(()).unwrap(); pending.await.unwrap().unwrap();
        assert_eq!(core.forge_account(&account.id).unwrap(), Some(account));
        assert_eq!(service.read_secret(&client.account.id).await.unwrap().1.revision, 1);
    }
}

pub(crate) mod acquired_native {
    use super::*;
    use crate::runtime::{Runtime, RuntimeConfig, ServerIdentity};
    use std::{sync::atomic::{AtomicBool, AtomicUsize, Ordering}, time::Duration};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    /// Hang guard for a whole native campaign. These tests run real SQLite,
    /// secret-store and TLS work in sequence (about a hundred fsyncs each), so on
    /// a disk shared with other writers they legitimately take minutes. Every
    /// hold inside them is released by the test itself, so this only turns a
    /// real hang into a failure (#274).
    const CAMPAIGN_GUARD: Duration = Duration::from_secs(600);
    /// Hang guard for one gated step to be reached.
    const STEP_GUARD: Duration = Duration::from_secs(60);
    use tokio_rustls::{rustls, TlsAcceptor};

    const ACCESS: &str = "acquired-native-access-canary-167";
    const REFRESH: &str = "acquired-native-refresh-canary-167";
    const ROTATED: &str = "acquired-native-rotated-canary-167";
    const NEXT: &str = "acquired-native-next-refresh-canary-167";
    const REDIRECT: &str = "http://127.0.0.1:48901/oauth/gitlab/callback";
    const APP: &str = "isolated-native-public-client";
    /// Hang guard for one case of a multi-case campaign. Each case builds its
    /// own Runtime and provider; a loaded host slows every case, so a single
    /// budget for all of them fails a healthy campaign. A hang still fails.
    const CASE_SETTLES: Duration = Duration::from_secs(60);

    async fn callback_reservation_at(port: u16) -> std::io::Result<(tokio::net::TcpListener, tokio::net::UdpSocket)> {
        let address = ("127.0.0.1", port);
        // UDP provides an exclusive, kernel-owned fixture lease without keeping
        // TCP bound while the real native listener is torn down and replaced.
        let lease = tokio::net::UdpSocket::bind(address).await?;
        let listener = tokio::net::TcpListener::bind(address).await?;
        Ok((listener, lease))
    }

    /// Rebinds a port whose socket this process just closed. A child that
    /// another test thread is spawning holds a copy of every open descriptor
    /// until its exec, so the closed socket can stay bound for that moment.
    /// Linux shutdown revokes a native callback listener's copy at once, but
    /// not a fixture socket's. macOS revokes neither; the native replacement
    /// bind waits out the same window.
    async fn rebind<T, Fut: Future<Output = std::io::Result<T>>>(mut bind: impl FnMut() -> Fut) -> std::io::Result<T> {
        let give_up = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            match bind().await {
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && tokio::time::Instant::now() < give_up => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                },
                result => return result,
            }
        }
    }

    fn automatic_callback_port_range() -> String {
        #[cfg(target_os = "linux")]
        let automatic = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").unwrap();
        #[cfg(target_os = "macos")]
        let automatic = {
            let output = std::process::Command::new("/usr/sbin/sysctl")
                .args(["-n", "net.inet.ip.portrange.first"]).output().unwrap();
            assert!(output.status.success(), "read automatic TCP port range");
            String::from_utf8(output.stdout).unwrap()
        };
        // "Start Port : 49152" from the IPv4 TCP dynamic range.
        #[cfg(windows)]
        let automatic = {
            let output = std::process::Command::new("netsh")
                .args(["int", "ipv4", "show", "dynamicport", "tcp"]).output().unwrap();
            assert!(output.status.success(), "read automatic TCP port range");
            String::from_utf8_lossy(&output.stdout).lines()
                .find_map(|line| line.split_once(':').filter(|(name, _)| name.trim() == "Start Port").map(|(_, port)| port.trim().to_owned()))
                .expect("netsh reports the dynamic start port")
        };
        automatic
    }

    pub(crate) async fn callback_reservation() -> (tokio::net::TcpListener, tokio::net::UdpSocket) {
        // Exclude port-zero listeners and retain ownership across TCP handoffs,
        // including other test processes whose NEXT counter starts at 1024.
        let automatic = automatic_callback_port_range();
        let first: usize = automatic.split_whitespace().next().unwrap().parse().unwrap();
        static NEXT: AtomicUsize = AtomicUsize::new(1024);
        loop {
            let port = NEXT.fetch_add(1, Ordering::Relaxed);
            assert!(port < first && port <= usize::from(u16::MAX), "no non-automatic callback fixture port available: candidate {port}, automatic range {}", automatic.trim());
            if let Ok(reservation) = callback_reservation_at(port as u16).await {
                return reservation;
            }
        }
    }

    #[tokio::test]
    async fn callback_port_lease_excludes_competing_fixtures_during_tcp_handoffs() {
        let (listener, lease) = callback_reservation().await;
        let address = listener.local_addr().unwrap();
        drop(listener);
        assert_eq!(callback_reservation_at(address.port()).await.unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
        let native = rebind(|| tokio::net::TcpListener::bind(address)).await.expect("the lease must not retain the TCP listener");
        drop(native);
        assert_eq!(callback_reservation_at(address.port()).await.unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
        drop(lease);
        let _replacement_fixture = rebind(|| callback_reservation_at(address.port())).await.expect("dropping the lease releases fixture ownership");
    }

    struct Fixture {
        origin: ForgeOrigin,
        pem: String,
        rotations: Arc<AtomicUsize>,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        receipt_mode: Arc<AtomicUsize>,
        receipt_status: Arc<AtomicUsize>,
        authorized_reads: Arc<AtomicUsize>,
        membership: Arc<AtomicBool>,
        installation_grant: Arc<AtomicUsize>,
        user: Arc<AtomicUsize>,
        stop: CancellationToken,
        seen: Arc<Mutex<Vec<(String, String)>>>,
    }
    impl Drop for Fixture { fn drop(&mut self) { self.stop.cancel(); } }
    impl Fixture {
        async fn start(provider: ForgeKind, expiring: bool) -> Self {
            Self::with_redirect(provider, expiring, REDIRECT.to_owned()).await
        }
        async fn with_redirect(provider: ForgeKind, expiring: bool, redirect: String) -> Self {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
            let pem = certificate.cert.pem();
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
            let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![certificate.cert.der().clone()], key.into()).unwrap();
            let acceptor = TlsAcceptor::from(Arc::new(config));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("https://{}", listener.local_addr().unwrap());
            let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(base.clone()), provider, web_base: base.clone(), rest_base: format!("{base}/api/{}", if provider == ForgeKind::Github { "v3" } else { "v4" }), graphql_base: None, ca_policy: Some(CaTrust::from_pem(pem.as_bytes()).unwrap().policy_ref()), revision: 1 };
            let rotations = Arc::new(AtomicUsize::new(0)); let entered = Arc::new(tokio::sync::Notify::new()); let release = Arc::new(tokio::sync::Notify::new());
            let receipt_mode = Arc::new(AtomicUsize::new(0)); let membership = Arc::new(AtomicBool::new(true)); let user = Arc::new(AtomicUsize::new(7)); let stop = CancellationToken::new();
            let receipt_status = Arc::new(AtomicUsize::new(200)); let authorized_reads = Arc::new(AtomicUsize::new(0));
            let installation_grant = Arc::new(AtomicUsize::new(0));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let fixture = Self { origin, pem, rotations: rotations.clone(), entered: entered.clone(), release: release.clone(), receipt_mode: receipt_mode.clone(), receipt_status: receipt_status.clone(), authorized_reads: authorized_reads.clone(), membership: membership.clone(), installation_grant: installation_grant.clone(), user: user.clone(), stop: stop.clone(), seen: seen.clone() };
            tokio::spawn(async move {
                loop {
                    let accepted = tokio::select! { _ = stop.cancelled() => break, result = listener.accept() => result };
                    let Ok((stream, _)) = accepted else { break; };
                    let acceptor = acceptor.clone(); let base = base.clone(); let rotations = rotations.clone(); let entered = entered.clone(); let release = release.clone(); let receipt_mode = receipt_mode.clone(); let membership = membership.clone(); let user = user.clone(); let stop = stop.clone();
                    let receipt_status = receipt_status.clone(); let authorized_reads = authorized_reads.clone();
                    let installation_grant = installation_grant.clone();
                    let seen = seen.clone();
                    let redirect = redirect.clone();
                    tokio::spawn(async move {
                        let Ok(mut stream) = acceptor.accept(stream).await else { return; };
                        let mut bytes = Vec::new(); let mut buffer = [0; 4096];
                        let (end, length) = loop {
                            let count = stream.read(&mut buffer).await.unwrap_or(0);
                            if count == 0 || bytes.len() > 64 * 1024 { return; }
                            bytes.extend_from_slice(&buffer[..count]);
                            if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                                let header = String::from_utf8_lossy(&bytes[..end]);
                                let length = header.lines().filter_map(|line| line.split_once(':')).find(|(name, _)| name.eq_ignore_ascii_case("content-length")).and_then(|(_, value)| value.trim().parse::<usize>().ok()).unwrap_or(0);
                                break (end + 4, length);
                            }
                        };
                        while bytes.len() < end + length {
                            let count = stream.read(&mut buffer).await.unwrap_or(0); if count == 0 { return; } bytes.extend_from_slice(&buffer[..count]);
                        }
                        let header = String::from_utf8_lossy(&bytes[..end]);
                        let path = header.lines().next().unwrap().split_ascii_whitespace().nth(1).unwrap().split('?').next().unwrap();
                        let authorization = header.lines().filter_map(|line| line.split_once(':')).find(|(name, _)| name.eq_ignore_ascii_case("authorization")).map(|(_, value)| value.trim());
                        seen.lock().push((path.to_owned(), authorization.unwrap_or_default().to_owned()));
                        let authorized = authorization.and_then(|value| value.strip_prefix("Bearer ")).is_some_and(|value| value == ROTATED);
                        let mut renewal_receipt = false;
                        let body = if path == "/login/device/code" {
                            serde_json::json!({"device_code":"native-fixture-device-code","user_code":"ABCD-EFGH","verification_uri":format!("{base}/login/device"),"expires_in":120,"interval":1})
                        } else if path == "/oauth/token" || path == "/login/oauth/access_token" {
                            assert!(!header.lines().any(|line| line.to_ascii_lowercase().starts_with("authorization:")));
                            let fields: BTreeMap<_, _> = url::form_urlencoded::parse(&bytes[end..end+length]).into_owned().collect();
                            assert_eq!(fields.get("client_id").map(String::as_str), Some(APP)); assert!(!fields.contains_key("client_secret"));
                            let renewing = fields.get("grant_type").is_some_and(|value| value == "refresh_token");
                            renewal_receipt = renewing;
                            if provider == ForgeKind::Gitlab { assert_eq!(fields.get("redirect_uri").map(String::as_str), Some(redirect.as_str())); }
                            if renewing {
                                assert!(fields.get("refresh_token").is_some_and(|value| value == REFRESH || value == NEXT));
                                rotations.fetch_add(1, Ordering::SeqCst); entered.notify_one();
                                tokio::select! { _ = stop.cancelled() => return, _ = release.notified() => {} }
                            }
                            let mut receipt = serde_json::json!({"access_token":if renewing {ROTATED} else {ACCESS},"refresh_token":if renewing {NEXT} else {REFRESH},"expires_in":if !renewing && expiring {15} else {7200},"token_type":"bearer"});
                            if provider == ForgeKind::Github { receipt["refresh_token_expires_in"] = serde_json::json!(86400); receipt["scope"] = serde_json::json!(""); }
                            if renewing {
                                match receipt_mode.load(Ordering::SeqCst) {
                                    1 => receipt["error"] = serde_json::json!("invalid_grant"),
                                    2 => receipt["error"] = serde_json::Value::Null,
                                    3 => { receipt.as_object_mut().unwrap().remove("refresh_token"); },
                                    7 => receipt = serde_json::json!({"error":"invalid_grant"}),
                                    8 => receipt = serde_json::json!({"error":"access_denied"}),
                                    _ => {},
                                }
                            }
                            if !renewing && receipt_mode.load(Ordering::SeqCst) == 9 { receipt = serde_json::json!({"error":"access_denied"}); }
                            if !renewing && receipt_mode.load(Ordering::SeqCst) == 10 { receipt = serde_json::json!({"error":"expired_token"}); }
                            receipt
                        } else if path == "/oauth/token/info" {
                            assert_eq!(provider, ForgeKind::Gitlab);
                            assert!(header.starts_with("GET "));
                            assert!(authorization.and_then(|value|value.strip_prefix("Bearer ")).is_some_and(|value|value==ACCESS || value==ROTATED));
                            serde_json::json!({"resource_owner_id":user.load(Ordering::SeqCst),"scope":["api"]})
                        } else if path.ends_with("/user/installations") {
                            let permissions = match installation_grant.load(Ordering::SeqCst) {
                                1 => serde_json::json!({"issues":"read"}),
                                2 => serde_json::json!({}),
                                3 => serde_json::json!({"issues":true}),
                                _ => serde_json::json!({"issues":"write"}),
                            };
                            serde_json::json!({"installations":[{"id":41,"app_id":167,"client_id":APP,"repository_selection":"selected","suspended_at":null,"suspended_by":null,"permissions":permissions}],"total_count":1})
                        } else if path.ends_with("/user/installations/41/repositories") {
                            serde_json::json!({"repositories":if membership.load(Ordering::SeqCst) {vec![serde_json::json!({"id":17,"node_id":"R_17","archived":false,"permissions":{"push":true}})]} else {vec![]}})
                        } else if path.ends_with("/user") {
                            serde_json::json!({"id":user.load(Ordering::SeqCst),"login":"native-user","username":"native-user"})
                        } else if path.ends_with("/after-renewal") {
                            if authorized { authorized_reads.fetch_add(1, Ordering::SeqCst); }
                            serde_json::json!({"authorized":authorized})
                        } else if path.ends_with("/publication-read") {
                            serde_json::json!({"name": if authorization == Some("Bearer original-scoped-canary") { "scoped-visible" } else { "app-visible" }})
                        } else { serde_json::json!({"ok":true}) };
                        let mut body = serde_json::to_vec(&body).unwrap();
                        let mode = if renewal_receipt { receipt_mode.load(Ordering::SeqCst) } else { 0 };
                        if mode == 4 { body = b"{".to_vec(); }
                        if mode == 5 { body.resize(128 * 1024, b' '); }
                        let length = body.len();
                        if mode == 6 { body.truncate(body.len() / 2); }
                        let status = if path.ends_with("/after-renewal") && !authorized { 401 } else if renewal_receipt { receipt_status.load(Ordering::SeqCst) } else { 200 };
                        let reason = match status { 200 => "OK", 400 => "Bad Request", 401 => "Unauthorized", 403 => "Forbidden", _ => "Error" };
                        let header = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
                        let _ = stream.write_all(header.as_bytes()).await; let _ = stream.write_all(&body).await; let _ = stream.shutdown().await;
                    });
                }
            });
            fixture
        }
        async fn acquire(&self, service: &ForgeAccounts, target: &ForgeCredentialTarget) -> AcquiredForgeCredential {
            let cancel = CancellationToken::new();
            if self.origin.provider == ForgeKind::Github {
                use crate::forge_github_auth::{GithubDeviceAuthorization, GithubDevicePoll};
                let mut login = GithubDeviceAuthorization::begin(&service.transport, target.origin().clone(), target.trust(), APP.into(), &cancel).await.unwrap();
                loop {
                    match login.poll().await.unwrap() {
                        GithubDevicePoll::Authorized(credential) => return credential,
                        GithubDevicePoll::Pending { retry_after } | GithubDevicePoll::SlowDown { retry_after } => tokio::time::sleep(retry_after).await,
                    }
                }
            } else {
                use crate::forge_gitlab_auth::{CallbackLocation, GitlabLogin, GitlabRegistration};
                let login = GitlabLogin::start(&service.transport, target.origin().clone(), target.trust(), GitlabRegistration { origin: target.origin().id.clone(), public_client_id: Zeroizing::new(APP.into()), redirect_uri: Zeroizing::new(REDIRECT.into()), scopes: vec!["api".into()] }, CallbackLocation::ControllingDevice, Duration::from_secs(30), &cancel).await.unwrap();
                let url = url::Url::parse(login.authorization_url()).unwrap();
                let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1.into_owned();
                let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("code", "native-fixture-code").append_pair("state", &state).finish();
                login.callback().submit(REDIRECT, Zeroizing::new(query)).unwrap();
                login.wait().await.unwrap()
            }
        }
    }
    fn make_runtime(dir: &std::path::Path, secrets: Arc<dyn SecretStore>) -> Arc<Runtime> {
        Runtime::with_factory(Arc::new(Core::open(&dir.join("state.db")).unwrap()), RuntimeConfig {
            identity: ServerIdentity { server_id: "acquired-native-167".into(), server_version: "isolated".into(), started_ms: 0 },
            data_dir: dir.into(), host: noli_host::Host::local(), launcher: Arc::new(noli_adapter_omp::LocalLauncher::default()), omp_path: None, secrets, live: Arc::new(|_, _| {}),
        }, Arc::new(|_| Arc::new(noli_adapter_fake::FakeAgent::new()))).unwrap()
    }
    /// Every file but the secret store, including SQLite's WAL. Empty files
    /// (lock markers and cache leases) hold nothing to leak, and SQLite's
    /// `-shm` index holds only frame numbers; Windows refuses to read either
    /// kind while it is locked in use.
    fn canaries_absent(dir: &std::path::Path) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().unwrap().is_dir() { canaries_absent(&entry.path()); }
            else if entry.file_type().unwrap().is_file() && name != "secrets.json" && !name.ends_with("-shm") && entry.metadata().unwrap().len() > 0 {
                let bytes = std::fs::read(entry.path()).unwrap_or_else(|error| panic!("{}: {error}", entry.path().display()));
                for token in [ACCESS, REFRESH, ROTATED, NEXT] { assert!(!bytes.windows(token.len()).any(|value| value == token.as_bytes()), "credential escaped SecretStore"); }
            }
        }
    }

    struct ReceiptRelay {
        backend: std::path::PathBuf,
        descriptor: noli_wire::ServerDescriptor,
        stop: CancellationToken,
        missing: AtomicUsize,
        fail_observe: tokio::sync::Notify,
        held: tokio::sync::Notify,
        requests: Mutex<Vec<&'static str>>,
    }
    async fn relay_upgrade(axum::extract::State(relay): axum::extract::State<Arc<ReceiptRelay>>, ws: axum::extract::ws::WebSocketUpgrade) -> axum::response::Response {
        ws.on_upgrade(move |socket| relay_receipts(relay, socket))
    }
    async fn relay_receipts(relay: Arc<ReceiptRelay>, mut native: axum::extract::ws::WebSocket) {
        use futures::{SinkExt, StreamExt};
        use noli_wire::{ClientMessage, ServerMessage, Outcome};
        use noli_ui_api::{UiCommand, ForgeLoginRequest as Login, UiCommandResult};
        let stream = noli_platform::ipc::connect(&noli_platform::ipc::Endpoint::new(&relay.backend)).await.unwrap();
        let (mut owner, _) = tokio_tungstenite::client_async(format!("ws://localhost{}", noli_wire::WS_PATH), stream).await.unwrap();
        let mut pending = std::collections::HashMap::new();
        let mut refuse_observe = false;
        loop {
            tokio::select! {
                biased;
                _ = relay.stop.cancelled() => break,
                _ = relay.fail_observe.notified() => {
                    refuse_observe = true;
                    if let Some(id) = pending.iter().find_map(|(id, kind)| (*kind == "observe").then_some(*id)) {
                        let outcome = Outcome::Err { error: noli_ui_api::UiError { class: noli_ui_api::ErrorClass::Unavailable,
                            code: "limit.requests".into(), message: "Injected lost observation receipt".into(), correlation_id: "receipt-relay".into(), retry: noli_ui_api::Retry::Never } };
                        native.send(axum::extract::ws::Message::Text(noli_wire::encode(&ServerMessage::Result { id, outcome }).unwrap().into())).await.unwrap();
                        pending.remove(&id);
                        refuse_observe = false;
                    }
                },
                frame = native.recv() => {
                    let Some(Ok(axum::extract::ws::Message::Text(text))) = frame else { break; };
                    if let ClientMessage::Request { id, request, .. } = noli_wire::decode(&text).unwrap() {
                        let kind = match request.command {
                            UiCommand::ForgeLogin { request: Login::Configuration { .. } } => "configuration",
                            UiCommand::ForgeLogin { request: Login::Begin { .. } } => "begin",
                            UiCommand::ForgeLogin { request: Login::Observe { .. } } => "observe",
                            UiCommand::ForgeLogin { request: Login::Callback { .. } } => "callback",
                            UiCommand::ForgeLogin { request: Login::Cancel { .. } } => "cancel",
                            _ => panic!("native login must not replay through another command"),
                        };
                        relay.requests.lock().push(kind); pending.insert(id, kind);
                        if kind == "observe" && refuse_observe { relay.fail_observe.notify_one(); }
                    }
                    if owner.send(tokio_tungstenite::tungstenite::Message::Text(text.to_string().into())).await.is_err() { break; }
                },
                frame = owner.next() => {
                    let Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) = frame else { break; };
                    let mut message: ServerMessage = noli_wire::decode(&text).unwrap();
                    if let ServerMessage::Result { id, outcome } = &mut message {
                        let Some(kind) = pending.remove(id) else { continue; };
                        let kind = Some(kind);
                        let mask = relay.missing.load(Ordering::SeqCst);
                        let terminal = matches!(&*outcome, Outcome::Ok { result: UiCommandResult::ForgeLogin(noli_ui_api::ForgeLoginResponse::Snapshot(snapshot)) } if snapshot.state.is_terminal());
                        if (kind == Some("begin") && mask & 1 != 0) || (kind == Some("callback") && mask & 2 != 0)
                            || (kind == Some("observe") && terminal && mask & 4 != 0) {
                            relay.held.notify_one(); continue;
                        }
                        if mask & 8 != 0 && let Outcome::Ok { result: UiCommandResult::ForgeLogin(noli_ui_api::ForgeLoginResponse::Snapshot(snapshot)) } = outcome {
                            snapshot.origin = ForgeOriginId("https://wrong-origin.example".into());
                        }
                    }
                    if native.send(axum::extract::ws::Message::Text(noli_wire::encode(&message).unwrap().into())).await.is_err() { break; }
                },
            }
        }
    }

    struct NativeHarness {
        directory: tempfile::TempDir,
        runtime: Arc<Runtime>,
        fixture: Fixture,
        pool: Arc<noli_client::Pool>,
        machine: String,
        peer_machine: Option<String>,
        redirect: String,
        _callback_port_lease: tokio::net::UdpSocket,
        relay: Arc<ReceiptRelay>,
        shutdown: CancellationToken,
        tasks: Vec<tokio::task::JoinHandle<()>>,
    }
    impl NativeHarness {
        async fn start(provider: ForgeKind, missing: usize) -> Self {
            Self::start_with_peer(provider, missing, None).await
        }
        async fn start_with_peer(provider: ForgeKind, missing: usize, peer: Option<&Self>) -> Self {
            use tokio::io::{AsyncBufReadExt, BufReader};
            use noli_client::{Pool, PoolConfig, Registry, BundledServers, ConnectOptions, ClientInfo, MeshClient};
            let directory = tempfile::tempdir().unwrap();
            let (reservation, callback_port_lease) = callback_reservation().await;
            let redirect = format!("http://127.0.0.1:{}/oauth/gitlab/callback", reservation.local_addr().unwrap().port());
            drop(reservation);
            let fixture = Fixture::with_redirect(provider, false, redirect.clone()).await;
            let store = Arc::new(FileStore::new(directory.path().join("secrets.json")));
            let runtime = make_runtime(directory.path(), store);
            runtime.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&fixture.origin).unwrap();
            runtime.native_settings.preferences_migrate(None).await.unwrap();
            let expected = runtime.native_settings.preferences_snapshot().await.unwrap().revision;
            let registration = if provider == ForgeKind::Gitlab {
                ForgePublicRegistration::Gitlab { client_id: APP.into(), redirect_uri: redirect.clone() }
            } else { ForgePublicRegistration::Github { client_id: APP.into() } };
            runtime.native_settings.preferences_apply(PreferencesApply { expected, scope: PreferenceScope::ThisMachine,
                edits: vec![PreferenceEdit { key: PreferenceKey::ForgeRegistration { origin: fixture.origin.id.clone() },
                    change: PreferenceChange::Set(PreferenceValue::ForgeRegistration(Some(registration))) }] }).await.unwrap();
            let core = runtime.core().clone();
            let auth = crate::auth::Authenticator::for_current_user(Arc::new(crate::auth::NoTokens)).unwrap();
            let descriptor = crate::descriptor("native-auth-consumer", &auth);
            let shutdown = CancellationToken::new();
            let shared = Arc::new(crate::rpc::Shared { runtime: runtime.clone(), hub: crate::hub::Hub::install(&core).unwrap(), core,
                sessions: crate::rpc::Sessions::new(auth.tokens().clone()), auth, descriptor: descriptor.clone(),
                inflight: Arc::default(), limits: noli_wire::Limits { ping_interval_ms: 3_600_000, idle_timeout_ms: 3_600_000, ..noli_wire::Limits::DEFAULT }, shutdown: shutdown.clone() });
            let backend = directory.path().join("owner.sock");
            let listener = crate::listener::UnixSocketListener::bind(&backend).unwrap();
            let server = tokio::spawn(async move { crate::rpc::serve(listener, shared).await.unwrap(); });
            let relay = Arc::new(ReceiptRelay { backend, descriptor, stop: CancellationToken::new(), missing: AtomicUsize::new(missing),
                fail_observe: tokio::sync::Notify::new(), held: tokio::sync::Notify::new(), requests: Mutex::default() });
            let relay_path = directory.path().join("relay.sock");
            let listener = crate::listener::Axum(crate::listener::UnixSocketListener::bind(&relay_path).unwrap());
            let app = axum::Router::new().route(noli_wire::DESCRIPTOR_PATH, axum::routing::get({
                let relay = relay.clone(); move || { let descriptor = relay.descriptor.clone(); async move { axum::Json(descriptor) } }
            })).route(noli_wire::WS_PATH, axum::routing::get(relay_upgrade)).with_state(relay.clone());
            let proxy = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
            // Substitute only the test helper's route. Pool, pinned requests,
            // authenticated RPC, the broker and account installation are real.
            let helper_path = directory.path().join("mesh.sock");
            let mut helper = noli_platform::ipc::LocalListener::bind(noli_platform::ipc::Endpoint::new(&helper_path)).unwrap();
            let instance = "a".repeat(64);
            let mut routes = BTreeMap::from([(instance.clone(), relay_path)]);
            if let Some(peer) = peer { routes.insert("b".repeat(64), peer.directory.path().join("relay.sock")); }
            let routes = Arc::new(Mutex::new(routes));
            let helper = tokio::spawn(async move {
                loop {
                    let stream = helper.accept().await.unwrap(); let routes = routes.clone();
                    tokio::spawn(async move {
                        let mut stream = BufReader::new(stream); let mut line = String::new(); stream.read_line(&mut line).await.unwrap();
                        let request: noli_mesh::MeshRequest = serde_json::from_str(&line).unwrap();
                        let response = match request {
                            noli_mesh::MeshRequest::Status => {
                                let mut status = noli_mesh::MeshStatus::disabled();
                                for instance in routes.lock().keys() {
                                    status.servers.push(noli_mesh::PairedServer { instance_id: instance.clone(), peer_id: "fixture".into(), name: "Fixture".into() });
                                }
                                serde_json::json!({"ok":true,"value":status})
                            },
                            noli_mesh::MeshRequest::Dial { instance_id } => {
                                let path = routes.lock().get(&instance_id).cloned().expect("dial must use a paired fixture route");
                                let owner = noli_platform::ipc::connect(&noli_platform::ipc::Endpoint::new(path)).await.unwrap();
                                stream.get_mut().write_all(b"{\"ok\":true,\"value\":null}\n").await.unwrap();
                                // Named pipes have no half-close: the client reads
                                // end of stream only once this end is dropped. So
                                // the relay ends both ways when either side ends,
                                // as a dropped mesh connection does.
                                let ((mut client_in, mut client_out), (mut owner_in, mut owner_out)) = (tokio::io::split(stream), tokio::io::split(owner));
                                tokio::select! {
                                    _ = tokio::io::copy(&mut client_in, &mut owner_out) => {}
                                    _ = tokio::io::copy(&mut owner_in, &mut client_out) => {}
                                }
                                return;
                            },
                            noli_mesh::MeshRequest::Forget { instance_id } => {
                                routes.lock().remove(&instance_id);
                                serde_json::json!({"ok":true,"value":null})
                            },
                            _ => panic!("unexpected helper request"),
                        };
                        stream.get_mut().write_all(format!("{response}\n").as_bytes()).await.unwrap();
                    });
                }
            });
            let (changed, mut events) = tokio::sync::watch::channel(());
            let pool = Pool::start(Registry::load(directory.path().join("machines.json")).unwrap(), PoolConfig {
                bundles: Arc::new(BundledServers::new(directory.path().join("no-bundles"))),
                options: ConnectOptions::new(ClientInfo { name: "native-auth".into(), version: "test".into(), device: "fixture".into(), kind: None }),
                local_server_dir: directory.path().join("unused-local"), local_data_dir: directory.path().join("unused-data"), mesh: MeshClient::new(helper_path),
            }, Arc::new(move |_| { changed.send_replace(()); }));
            pool.attach("main");
            let machine = pool.add("Fixture", instance).await.unwrap().machine.id;
            let peer_machine = if peer.is_some() { Some(pool.add("Peer fixture", "b".repeat(64)).await.unwrap().machine.id) } else { None };
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let machines = pool.machines();
                    if std::iter::once(&machine).chain(peer_machine.iter()).all(|id|
                        machines.iter().any(|view| &view.machine.id == id && matches!(view.state, noli_client::ConnectionState::Connected { .. }))) { break; }
                    events.changed().await.unwrap();
                }
            }).await.unwrap();
            Self { directory, runtime, fixture, pool, machine, peer_machine, redirect, _callback_port_lease: callback_port_lease, relay, shutdown, tasks: vec![server, proxy, helper] }
        }
        async fn begin<F, Fut>(&self, open: F) -> ForgeLoginView
        where F: FnOnce(String) -> Fut + Send + 'static, Fut: Future<Output = std::result::Result<(), UiError>> + Send {
            let configuration = self.pool.forge_login_configuration(&self.machine, self.fixture.origin.id.clone()).await.unwrap();
            let view = self.pool.forge_login_begin("main", &self.machine, ForgeLoginBegin { origin: self.fixture.origin.id.clone(),
                scope: ForgeCredentialScope::ThisMachine, reconnect: None }, configuration.revision, open).unwrap();
            assert_eq!(view.state, ForgeLoginState::Starting); assert_eq!(view.sequence, 0); view
        }
        async fn terminal(&self, mut view: ForgeLoginView) -> ForgeLoginView {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !view.state.is_terminal() { view = self.pool.forge_login_observe("main", &self.machine, &view.id, view.sequence).await.unwrap(); }
                view
            }).await.unwrap()
        }
        async fn stop(self) {
            self.pool.shutdown().await; self.relay.stop.cancel(); self.shutdown.cancel(); self.runtime.shutdown().await;
            for task in &self.tasks { task.abort(); }
            canaries_absent(self.directory.path());
        }
    }
    async fn native_callback(url: String) -> std::result::Result<(), UiError> {
        let authorization = url::Url::parse(&url).unwrap();
        let fields: BTreeMap<_, _> = authorization.query_pairs().into_owned().collect();
        let redirect = url::Url::parse(&fields["redirect_uri"]).unwrap();
        let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("state", &fields["state"]).append_pair("code", "native-pool-code").finish();
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", redirect.port().unwrap())).await.unwrap();
        stream.write_all(format!("GET {}?{query} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", redirect.path(), redirect.port().unwrap()).as_bytes()).await.unwrap();
        let mut bytes = Vec::new(); stream.read_to_end(&mut bytes).await.unwrap();
        assert!(bytes.starts_with(b"HTTP/1.1 200")); Ok(())
    }

    #[tokio::test]
    async fn native_pool_lost_receipts_never_deny_a_committed_installation() {
            for (provider, missing, exit) in [
                (ForgeKind::Gitlab, 0, "transport"), (ForgeKind::Gitlab, 0, "deadline"),
                (ForgeKind::Gitlab, 0, "cancel"), (ForgeKind::Gitlab, 0, "observe"),
                (ForgeKind::Gitlab, 2, "transport"), (ForgeKind::Gitlab, 2, "terminal"),
                (ForgeKind::Github, 1, "transport"), (ForgeKind::Github, 1, "deadline"),
                (ForgeKind::Github, 1, "cancel"), (ForgeKind::Github, 0, "terminal"),
                (ForgeKind::Github, 0, "browser"),
                (ForgeKind::Gitlab, 0, "terminal"),
                (ForgeKind::Gitlab, 4, "lost_terminal"), (ForgeKind::Gitlab, 0, "validation"),
            ] {
                let h = NativeHarness::start(provider, missing).await;
                let barrier = Arc::new(crate::forge_login::InstallationDeliveryBarrier::default());
                *h.runtime.forge_logins.installation_delivery.lock() = Some(barrier.clone());
                let (browser_exit, exit_receiver) = tokio::sync::oneshot::channel();
                let view = if exit == "browser" {
                    h.begin(move |_| async move {
                        exit_receiver.await.unwrap();
                        Err(UiError { class: ErrorClass::Unavailable, code: "browser.failed".into(), message: "Browser launch failed".into(), correlation_id: "test-browser".into(), retry: Retry::Never })
                    }).await
                } else if provider == ForgeKind::Gitlab { h.begin(native_callback).await }
                    else { h.begin(|_| async { Ok(()) }).await };
                tokio::time::timeout(Duration::from_secs(15), barrier.reached.notified()).await.unwrap();
                let account = barrier.receipt.lock().clone().expect("real account ingress returned").unwrap();
                assert_eq!(h.runtime.core().forge_account(&account).unwrap().unwrap().state, ForgeAccountState::Ready);
                assert!(h.runtime.forge_accounts().read_secret(&account).await.unwrap().1.refresh.is_some());
                match exit {
                    "transport" => h.relay.stop.cancel(),
                    "cancel" => h.pool.forge_login_cancel("main", &h.machine, &view.id).unwrap(),
                    "deadline" => { tokio::time::pause(); tokio::time::advance(Duration::from_secs(901)).await; tokio::time::resume(); },
                    "observe" => h.relay.fail_observe.notify_one(),
                    "terminal" => barrier.release.notify_one(),
                    "browser" => { browser_exit.send(()).unwrap(); },
                    "validation" => { h.relay.missing.store(8, Ordering::SeqCst); barrier.release.notify_one(); },
                    "lost_terminal" => {
                        barrier.release.notify_one();
                        tokio::time::timeout(Duration::from_secs(5), h.relay.held.notified()).await.unwrap();
                        h.relay.stop.cancel();
                    },
                    _ => unreachable!(),
                }
                let terminal = h.terminal(view).await;
                if exit == "terminal" { assert_eq!(terminal.state, ForgeLoginState::Succeeded { account: account.clone() }); }
                else { assert_eq!(terminal.state, ForgeLoginState::Failed { reason: ForgeLoginFailureReason::UnknownOutcome }); }
                barrier.release.notify_one();
                assert_eq!(h.runtime.core().forge_account(&account).unwrap().unwrap().state, ForgeAccountState::Ready);
                let requests = h.relay.requests.lock().clone();
                assert_eq!(requests.iter().filter(|kind| **kind == "begin").count(), 1);
                assert_eq!(requests.iter().filter(|kind| **kind == "callback").count(), usize::from(provider == ForgeKind::Gitlab));
                assert_eq!(h.fixture.seen.lock().iter().filter(|(path, _)| path.ends_with("/oauth/token") || path.ends_with("/login/oauth/access_token")).count(), 1);
                h.stop().await;
            }
    }

    #[tokio::test]
    async fn native_pool_preserves_preadmission_failures_and_authoritative_denial_or_expiry() {
        for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
            let h = NativeHarness::start(provider, 0).await;
            let view = h.pool.forge_login_begin("main", &h.machine, ForgeLoginBegin { origin: h.fixture.origin.id.clone(),
                scope: ForgeCredentialScope::ThisMachine, reconnect: None }, "stale-before-admission".into(), |_| async { panic!("invalid configuration must not open a browser") }).unwrap();
            assert_eq!(h.terminal(view).await.state, ForgeLoginState::Failed { reason: ForgeLoginFailureReason::InvalidConfiguration });
            assert!(!h.relay.requests.lock().contains(&"begin"));
            h.fixture.receipt_mode.store(9, Ordering::SeqCst);
            let view = if provider == ForgeKind::Gitlab { h.begin(native_callback).await } else { h.begin(|_| async { Ok(()) }).await };
            assert_eq!(h.terminal(view).await.state, ForgeLoginState::Failed { reason: ForgeLoginFailureReason::Denied });
            if provider == ForgeKind::Github {
                h.fixture.receipt_mode.store(10, Ordering::SeqCst);
                let view = h.begin(|_| async { Ok(()) }).await;
                assert_eq!(h.terminal(view).await.state, ForgeLoginState::Failed { reason: ForgeLoginFailureReason::Expired });
            }
            assert!(h.runtime.core().forge_accounts().unwrap().is_empty());
            h.stop().await;
        }
    }

    #[tokio::test]
    async fn native_pool_replacement_reload_and_teardown_release_the_exact_listener() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            for disposition in ["replace", "reload", "detach", "remove", "shutdown"] {
                let h = NativeHarness::start(ForgeKind::Gitlab, 0).await;
                let (opened, receive) = tokio::sync::oneshot::channel();
                let old = h.begin(move |_| async move { opened.send(()).unwrap(); std::future::pending().await }).await;
                if receive.await.is_err() {
                    let terminal = h.terminal(old.clone()).await;
                    panic!("{disposition} initial login did not open its browser: {:?}; registered callback {}; automatic port range {}", terminal.state, h.redirect, automatic_callback_port_range().trim());
                }
                let redirect = url::Url::parse(&h.redirect).unwrap();
                let address = ("127.0.0.1", redirect.port().unwrap());
                let (accepted, _, release) = h.pool.forge_login_hold_cleanup("main", &h.machine, &old.id).unwrap();
                release.cancel();
                let mut child = tokio::net::TcpStream::connect(address).await.unwrap();
                child.write_all(b"GET /oauth/gitlab/callback?").await.unwrap();
                accepted.cancelled().await;
                match disposition {
                    "reload" => h.pool.attach("main"),
                    "detach" => { h.pool.detach("main"); h.pool.attach("main"); },
                    "remove" => { h.pool.remove(&h.machine).await.unwrap(); },
                    "shutdown" => h.pool.shutdown().await,
                    _ => {},
                }
                if matches!(disposition, "replace" | "reload" | "detach") {
                    let (opened, receive) = tokio::sync::oneshot::channel();
                    let replacement = h.begin(move |_| async move { opened.send(()).unwrap(); Ok(()) }).await;
                    if receive.await.is_err() {
                        let terminal = h.terminal(replacement.clone()).await;
                        panic!("{disposition} replacement did not open its browser: {:?}; registered callback {}; automatic port range {}", terminal.state, h.redirect, automatic_callback_port_range().trim());
                    }
                    assert!(h.pool.forge_login_observe("main", &h.machine, &old.id, 0).await.is_err());
                    assert!(tokio::net::TcpListener::bind(address).await.is_err(), "replacement owns the same registered port");
                    h.pool.forge_login_cancel("main", &h.machine, &replacement.id).unwrap();
                    assert_eq!(h.terminal(replacement).await.state, ForgeLoginState::Failed { reason: ForgeLoginFailureReason::Cancelled });
                    h.pool.shutdown().await;
                }
                let mut bytes = Vec::new();
                assert!(tokio::time::timeout(Duration::from_secs(3), child.read_to_end(&mut bytes)).await.is_ok());
                let listener = rebind(|| tokio::net::TcpListener::bind(address)).await.expect("teardown acknowledgement must release the actual socket");
                drop(listener);
                assert!(h.runtime.core().forge_accounts().unwrap().is_empty());
                assert!(!h.relay.requests.lock().contains(&"callback"));
                h.stop().await;
            }
        }).await.expect("native ownership handoffs must release every listener and child");
    }

    #[tokio::test]
    async fn native_pool_remove_waits_for_its_retired_machine_without_cancelling_replacement() {
        struct ReleaseCleanup(CancellationToken);
        impl Drop for ReleaseCleanup { fn drop(&mut self) { self.0.cancel(); } }

        tokio::time::timeout(CAMPAIGN_GUARD, async {
            for replace_waiting_b in [false, true] {
                let b = NativeHarness::start(ForgeKind::Gitlab, 0).await;
                let b_redirect = url::Url::parse(&b.redirect).unwrap();
                let b_address = ("127.0.0.1", b_redirect.port().unwrap());
                // Reserve B's exact registration while A chooses its own port.
                let reservation = tokio::net::TcpListener::bind(b_address).await.unwrap();
                let a = NativeHarness::start_with_peer(ForgeKind::Gitlab, 0, Some(&b)).await;
                drop(reservation);
                let machine_b = a.peer_machine.as_ref().unwrap();
                assert_ne!(&a.machine, machine_b);
                let configuration = a.pool.forge_login_configuration(machine_b, b.fixture.origin.id.clone()).await.unwrap();
                let request = ForgeLoginBegin { origin: b.fixture.origin.id.clone(), scope: ForgeCredentialScope::ThisMachine, reconnect: None };

                let (opened_a, receive_a) = tokio::sync::oneshot::channel();
                let old = a.begin(move |_| async move { opened_a.send(()).unwrap(); std::future::pending().await }).await;
                receive_a.await.unwrap();
                let (accepted, entered, release) = a.pool.forge_login_hold_cleanup("main", &a.machine, &old.id).unwrap();
                let release = ReleaseCleanup(release);
                let a_redirect = url::Url::parse(&a.redirect).unwrap();
                let a_address = ("127.0.0.1", a_redirect.port().unwrap());
                let mut child = tokio::net::TcpStream::connect(a_address).await.unwrap();
                child.write_all(b"GET /oauth/gitlab/callback?").await.unwrap();
                accepted.cancelled().await;

                if replace_waiting_b {
                    let abandoned = a.pool.forge_login_begin("main", machine_b, request.clone(), configuration.revision.clone(), |_| async {
                        panic!("a cancelled successor must not reach its browser");
                    }).unwrap();
                    assert_eq!(abandoned.state, ForgeLoginState::Starting);
                }
                let (opened_b, receive_b) = tokio::sync::oneshot::channel();
                let replacement = a.pool.forge_login_begin("main", machine_b, request, configuration.revision, move |_| async move {
                    opened_b.send(()).unwrap(); Ok(())
                }).unwrap();
                assert_eq!(replacement.state, ForgeLoginState::Starting);
                entered.cancelled().await;
                assert!(a.pool.forge_login_observe("main", &a.machine, &old.id, 0).await.is_err());
                assert!(!b.relay.requests.lock().contains(&"begin"), "B must wait for A's actual cleanup");

                let mut removal = Box::pin(a.pool.remove(&a.machine));
                let early = tokio::time::timeout(Duration::from_millis(250), &mut removal).await;
                let removed_early = early.is_ok();
                if let Ok(result) = early { result.unwrap(); }
                let listener_still_owned = tokio::net::TcpListener::bind(a_address).await.is_err();
                let mut byte = [0];
                let child_still_owned = matches!(child.try_read(&mut byte), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock);
                assert!(!b.relay.requests.lock().contains(&"begin"));
                release.0.cancel();
                if !removed_early { removal.as_mut().await.unwrap(); }
                drop(removal);

                // A's removal must finish while B remains a real, active login.
                receive_b.await.unwrap();
                let current = a.pool.forge_login_observe("main", machine_b, &replacement.id, 0).await.unwrap();
                assert!(!current.state.is_terminal(), "removing A must not cancel B");
                assert!(a.pool.machines().iter().any(|view| &view.machine.id == machine_b && matches!(view.state, noli_client::ConnectionState::Connected { .. })));
                let mut bytes = Vec::new();
                tokio::time::timeout(STEP_GUARD, child.read_to_end(&mut bytes)).await.unwrap().unwrap();
                let released = rebind(|| tokio::net::TcpListener::bind(a_address)).await.expect("A removal must release A's exact port");
                drop(released);
                assert!(tokio::net::TcpListener::bind(b_address).await.is_err(), "B still owns its own callback listener");
                assert_eq!(b.relay.requests.lock().iter().filter(|kind| **kind == "begin").count(), 1);
                assert!(!a.relay.requests.lock().contains(&"callback"));
                assert!(!b.relay.requests.lock().contains(&"callback"));
                assert!(a.runtime.core().forge_accounts().unwrap().is_empty());
                assert!(b.runtime.core().forge_accounts().unwrap().is_empty());
                a.pool.forge_login_cancel("main", machine_b, &replacement.id).unwrap();
                a.stop().await;
                b.stop().await;
                assert!(listener_still_owned && child_still_owned, "the barrier must hold the actual listener and accepted child");
                assert!(!removed_early, "removing A acknowledged cleanup while A's retired listener and accepted child were held behind B");
            }
        }).await.expect("cross-machine cleanup must finish without awaiting the replacement's lifetime");
    }

    #[tokio::test]
    async fn replacement_publication_pairs_consumers_through_commit_and_rollback() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            for writer in ["reconnect", "import"] {
                for rollback in [false, true] {
                    for expiring in [false, true] {
                        let fixture = Fixture::start(ForgeKind::Github, expiring).await;
                        let dir = tempfile::tempdir().unwrap();
                        let core = Arc::new(Core::open(&dir.path().join("state.db")).unwrap());
                        core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().unwrap(), fixture.pem.as_bytes()).unwrap();
                        core.put_forge_origin(&fixture.origin).unwrap();
                        let store = Arc::new(PausedSecretStore::new(dir.path().join("secrets.json")));
                        let service = ForgeAccounts::new(core.clone(), store.clone(), NativeTransport::new(TransportConfig::default()).unwrap(),
                            Arc::new(ForgeResourceCache::open(dir.path()).unwrap()));
                        let scope = if writer == "import" { ForgeCredentialScope::Fleet } else { ForgeCredentialScope::ThisMachine };
                        let old = if expiring {
                            let target = service.prepare_acquired(&fixture.origin.id, scope, None).unwrap();
                            let acquired = fixture.acquire(&service, &target).await;
                            let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                            let (_, mut secret) = service.read_secret(&account.id).await.unwrap();
                            secret.expires_ms = None;
                            store.set(&secret_key(&account.id), &secret.encode().unwrap()).unwrap();
                            account
                        } else {
                            service.connect_token(&fixture.origin.id, Zeroizing::new("original-scoped-canary".into()), scope, &CancellationToken::new()).await.unwrap()
                        };
                        let repository = ForgeRepositoryRef { origin: fixture.origin.id.clone(), id: StableRepositoryId::Github { repository_id: "17".into(), node_id: "R_17".into() } };
                        service.bind_repository(&repository, &old.id).unwrap();
                        let retained = service.client_for_repository(&repository).await.unwrap();
                        let context = retained.cache_context(&repository).await.unwrap();
                        let resource = ForgeResource { handle: ForgeResourceHandle { origin: repository.origin.clone(), account: old.id.clone(), repository: repository.id.clone(),
                            kind: ForgeResourceKind::Label, resource: ForgeResourceId::Github { id: "33".into(), node_id: Some("L_33".into()), number: None }, web_url: format!("{}/team/repo/labels/33", fixture.origin.web_base) },
                            data: ForgeResourceData::Label(LabelResource { name: "before-read".into(), description: None, color: "123456".into(), extension: ForgeExtension::Github(GithubLabel { node_id: "L_33".into(), default: false }) }) };
                        let (original, original_secret) = service.read_secret(&old.id).await.unwrap();
                        let target = service.prepare_acquired(&fixture.origin.id, scope, Some(&old.id)).unwrap();
                        let acquired = fixture.acquire(&service, &target).await;
                        let cancel = CancellationToken::new();
                        let (entered, release) = PausedSecretStore::pause(&store.cas);
                        let installing = if writer == "reconnect" {
                            let owner = service.clone(); let cancel = cancel.clone();
                            tokio::spawn(async move { owner.connect_acquired(target, acquired, &cancel).await.map(|_| ()) })
                        } else {
                            let mut account = old.clone(); account.method = ForgeAuthMethod::GithubApp;
                            account.installations = vec!["41".into(), "42".into()]; account.source_machine = Some("signed-fixture-owner".into());
                            let secret = ForgeSecret { access: acquired.access, refresh: acquired.refresh, expires_ms: acquired.expires_ms, issued_ms: acquired.issued_ms,
                                refresh_expires_ms: acquired.refresh_expires_ms, grant: Some(ForgeGrant::GithubDevice),
                                public_client_id: Some(APP.into()), redirect_uri: None, revision: original_secret.revision + 1, refresh_pending: false, gitlab_scopes_verified: false };
                            let payload = ForgeSyncPayload { account, origin: fixture.origin.clone(), ca_pem: Some(fixture.pem.as_bytes().to_vec()), secret };
                            let owner = service.clone(); let id = old.id.clone();
                            tokio::spawn(async move {
                                let guard = owner.sync_lock(&id).await;
                                tokio::task::spawn_blocking(move || { let _guard = guard; owner.sync_install(payload, false).map(|installed| assert!(installed)) }).await.unwrap()
                            })
                        };
                        tokio::time::timeout(STEP_GUARD, entered.notified()).await.unwrap();
                        assert_eq!(core.forge_account(&old.id).unwrap(), Some(old.clone()));
                        assert_eq!(service.read_secret(&old.id).await.unwrap().1.revision, original_secret.revision + 1);
                        let before = fixture.seen.lock().len();
                        let new_origin = service.client_for_origin(&fixture.origin.id, &old.id);
                        let mut new_repository = Box::pin(service.client_for_repository(&repository));
                        tokio::pin!(new_origin);
                        assert!(futures::poll!(&mut new_origin).is_pending(), "new leases must wait for publication");
                        assert!(futures::poll!(&mut new_repository).is_pending());
                        let reading = retained.clone(); let cache_context = context.clone(); let mut cached = resource.clone(); let owner = service.clone();
                        let read = tokio::spawn(async move {
                            let response = reading.request(ApiRequest::get("publication-read"), &CancellationToken::new()).await?;
                            let body: serde_json::Value = response.json()?;
                            let ForgeResourceData::Label(label) = &mut cached.data else { unreachable!(); };
                            label.name = body["name"].as_str().unwrap().to_owned();
                            reading.ensure_current().await?;
                            owner.resource_cache().store_200(&cache_context, cached, now_ms(), ForgeValidators::default()).map_err(storage)?;
                            reading.ensure_current().await
                        });
                        let writing = retained.clone();
                        let mutation = tokio::spawn(async move { writing.request(ApiRequest::mutation(noli_forge::transport::MutationMethod::Post, "publication-write", Some(b"{}".to_vec())), &CancellationToken::new()).await });
                        let owner = service.clone(); let renewing = retained.clone();
                        let mut renewal = tokio::spawn(async move { owner.renew(&renewing).await });
                        assert!(tokio::time::timeout(Duration::from_millis(100), &mut renewal).await.is_err());
                        assert_eq!(fixture.seen.lock().len(), before, "no provisional bearer or refresh may reach the provider");
                        assert_eq!(fixture.rotations.load(Ordering::SeqCst), 0);
                        // Abandon this queued repository consumer. Its later
                        // replacement must not join the old activation's flight.
                        drop(new_repository);
                        if rollback {
                            if writer == "reconnect" { cancel.cancel(); }
                            else {
                                let mut newer = old.clone(); newer.verified_ms += 1;
                                assert!(core.compare_exchange_forge_account(Some(&old), &newer).unwrap());
                            }
                        }
                        release.send(()).unwrap();
                        assert_eq!(installing.await.unwrap().is_err(), rollback);
                        fixture.release.notify_one();
                        let origin_lease = new_origin.await.unwrap();
                        assert_eq!(origin_lease.authorization_generation(), old.authorization_generation + u64::from(!rollback));
                        assert_eq!(renewal.await.unwrap().is_ok(), rollback);
                        assert_eq!(read.await.unwrap().is_ok(), rollback);
                        assert_eq!(mutation.await.unwrap().is_ok(), rollback);
                        let repository_lease = service.client_for_repository(&repository).await;
                        if !rollback && expiring && writer == "import" {
                            assert!(repository_lease.is_err(), "Fleet renewal still requires its existing lease");
                        } else {
                            let repository_lease = repository_lease.unwrap();
                            assert_eq!(repository_lease.account.method, if rollback { old.method } else { ForgeAuthMethod::GithubApp });
                            assert_eq!(repository_lease.account.installations, if rollback { old.installations.clone() } else if writer == "import" { vec!["41".into(), "42".into()] } else { vec!["41".into()] });
                        }
                        if rollback {
                            assert!(*service.read_secret(&old.id).await.unwrap().0 == *original, "rollback restores the exact published bundle");
                            assert_eq!(retained.cache_context(&repository).await.unwrap(), context);
                            let cached = service.resource_cache().read(&context, &resource.handle, true).unwrap().unwrap();
                            let ForgeResourceData::Label(label) = cached.resource.data else { unreachable!(); };
                            assert_eq!(label.name, if expiring { "app-visible" } else { "scoped-visible" }, "rollback must not leave a provisional response cached under old authority");
                            let requests = fixture.seen.lock();
                            let dispatched: Vec<_> = requests.iter().filter(|(path, _)| path.ends_with("publication-read") || path.ends_with("publication-write")).collect();
                            assert_eq!(dispatched.len(), 2);
                            for (_, bearer) in dispatched { assert_eq!(bearer, &format!("Bearer {}", original_secret.access.as_str())); }
                        } else {
                            assert!(retained.cache_context(&repository).await.is_err());
                            assert!(service.resource_cache().read(&context, &resource.handle, true).is_err());
                            let (_, current) = service.credential_snapshot(&origin_lease).await.unwrap();
                            assert_eq!(current.revision, original_secret.revision + if expiring && writer == "reconnect" { 2 } else { 1 });
                            assert_eq!(current.grant, Some(ForgeGrant::GithubDevice));
                            assert!(!fixture.seen.lock().iter().any(|(path, _)| path.ends_with("publication-read") || path.ends_with("publication-write")));
                        }
                        canaries_absent(dir.path());
                    }
                }
            }
        }).await.expect("publication consumer schedules must settle");
    }

    // Inject only the fleet coordination boundary. Credential acquisition,
    // refresh HTTP, exact-value vault commits and account fences remain native.
    struct ControlledRefreshSync {
        service: std::sync::Weak<ForgeAccounts>,
        fail_before: AtomicBool,
        hold_rejection: AtomicBool,
        rejection_entered: tokio::sync::Notify,
        rejection_release: tokio::sync::Notify,
    }
    impl ControlledRefreshSync {
        fn attach(service: &Arc<ForgeAccounts>, fail_before: bool, hold_rejection: bool) -> Arc<Self> {
            let sync = Arc::new(Self { service: Arc::downgrade(service), fail_before: AtomicBool::new(fail_before),
                hold_rejection: AtomicBool::new(hold_rejection), rejection_entered: tokio::sync::Notify::new(), rejection_release: tokio::sync::Notify::new() });
            service.attach_sync(sync.clone()).unwrap();
            sync
        }
    }
    #[async_trait]
    impl ForgeSecretSync for ControlledRefreshSync {
        async fn saved(&self, _: &NativeForgeAccount, _: &ForgeSecret, _: &ForgeOrigin) -> Result<()> { panic!("fixture attaches after installation") }
        async fn withdraw(&self, _: &ForgeAccountId, _: bool) -> Result<()> { panic!("fixture never withdraws") }
        fn may_access(&self, _: &NativeForgeAccount) -> bool { true }
        async fn before_refresh(&self, _: &NativeForgeAccount, _: bool) -> Result<Option<u64>> {
            if self.fail_before.load(Ordering::SeqCst) { return Err(ForgeError::Failed("Injected pre-stage sync failure.".into())); }
            Ok(Some(19))
        }
        async fn commit_refresh(&self, account: &NativeForgeAccount, origin: &ForgeOrigin, epoch: u64, expected: &str, replacement: &str) -> Result<bool> {
            assert_eq!(epoch, 19);
            let service = self.service.upgrade().unwrap();
            let guard = service.sync_lock(&account.id).await;
            let account = account.clone(); let origin = origin.clone();
            let expected = Zeroizing::new(expected.to_owned()); let replacement = Zeroizing::new(replacement.to_owned());
            tokio::task::spawn_blocking(move || {
                let _guard = guard;
                service.sync_commit(&account, &origin, &expected, &replacement)
            }).await.unwrap()
        }
        async fn rejected(&self, _: &NativeForgeAccount) -> Result<()> {
            if self.hold_rejection.load(Ordering::SeqCst) {
                self.rejection_entered.notify_one();
                self.rejection_release.notified().await;
            }
            Ok(())
        }
    }
    fn isolated_accounts(fixture: &Fixture, dir: &std::path::Path, store: Arc<dyn SecretStore>) -> Arc<ForgeAccounts> {
        let core = Arc::new(Core::open(&dir.join("state.db")).unwrap());
        core.put_forge_ca_policy(fixture.origin.ca_policy.as_ref().unwrap(), fixture.pem.as_bytes()).unwrap();
        core.put_forge_origin(&fixture.origin).unwrap();
        ForgeAccounts::new(core, store, NativeTransport::new(TransportConfig::default()).unwrap(), Arc::new(ForgeResourceCache::open(dir).unwrap()))
    }

    #[tokio::test]
    async fn native_app_read_admission_does_not_require_hierarchy_write_grant() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            let fixture = Fixture::start(ForgeKind::Github, false).await; let dir = tempfile::tempdir().unwrap();
            let service = isolated_accounts(&fixture, dir.path(), Arc::new(FileStore::new(dir.path().join("secrets.json"))));
            let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
            let acquired = fixture.acquire(&service, &target).await;
            let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
            let repository = ForgeRepositoryRef { origin: fixture.origin.id.clone(), id: StableRepositoryId::Github { repository_id: "17".into(), node_id: "R_17".into() } };
            service.bind_repository(&repository, &account.id).unwrap();
            for grant in 0..=3 {
                fixture.installation_grant.store(grant, Ordering::SeqCst);
                let client = service.client_for_repository(&repository).await.unwrap();
                let context = client.cache_context(&repository).await.unwrap();
                let permission = noli_forge::forge_issues::github_installation_permission(&client, &context, &CancellationToken::new()).await.unwrap();
                assert!(matches!(permission.repository_access, ForgeAccountPermission::Allowed));
                match grant {
                    0 => assert!(matches!(permission.hierarchy_write, ForgeAccountPermission::Allowed)),
                    1 | 2 => assert!(matches!(permission.hierarchy_write, ForgeAccountPermission::Denied { .. })),
                    _ => assert!(matches!(permission.hierarchy_write, ForgeAccountPermission::Unknown { .. })),
                }
                assert_eq!(client.request(ApiRequest::get("publication-read"), &CancellationToken::new()).await.unwrap().json::<serde_json::Value>().unwrap()["name"], "app-visible");
            }
            fixture.membership.store(false, Ordering::SeqCst);
            assert!(matches!(service.client_for_repository(&repository).await, Err(ForgeError::PermissionDenied(_))));
            assert_eq!(fixture.rotations.load(Ordering::SeqCst), 0);
            canaries_absent(dir.path());
        }).await.expect("readable App repositories must survive missing write authority");
    }

    #[tokio::test]
    async fn native_refresh_pre_stage_failure_releases_valid_authority_and_recovers() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            let fixture = Fixture::start(ForgeKind::Gitlab, true).await; let dir = tempfile::tempdir().unwrap();
            let service = isolated_accounts(&fixture, dir.path(), Arc::new(FileStore::new(dir.path().join("secrets.json"))));
            let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::Fleet, None).unwrap();
            let acquired = fixture.acquire(&service, &target).await;
            let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
            let sync = ControlledRefreshSync::attach(&service, true, false);
            let repository = ForgeRepositoryRef { origin: fixture.origin.id.clone(), id: StableRepositoryId::Gitlab { project_id: "17".into() } };
            service.bind_repository(&repository, &account.id).unwrap();
            let client = service.client_for_repository(&repository).await.unwrap();
            let before = service.read_secret(&account.id).await.unwrap().0;
            assert!(matches!(client.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await,
                Err(ForgeError::Failed(message)) if message == "Injected pre-stage sync failure."));
            assert_eq!(fixture.rotations.load(Ordering::SeqCst), 0);
            assert!(*service.read_secret(&account.id).await.unwrap().0 == *before);
            assert_eq!(service.sync_account(&account.id).unwrap(), Some(account.clone()));
            client.ensure_current().await.unwrap();
            service.cache_lease_for_repository(&repository).await.unwrap().ensure_current().await.unwrap();
            let fresh = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
            sync.fail_before.store(false, Ordering::SeqCst); fixture.release.notify_one();
            assert_eq!(fresh.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await.unwrap().json::<serde_json::Value>().unwrap()["authorized"], true);
            assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
            let (_, receipt) = service.read_secret(&account.id).await.unwrap();
            assert!(!receipt.refresh_pending); assert_eq!(receipt.revision, 2);
            assert_eq!(service.sync_account(&account.id).unwrap(), Some(account));
            canaries_absent(dir.path());
        }).await.expect("a pre-stage sync failure must not retain a completed authority fence");
    }

    #[tokio::test]
    async fn native_refresh_cleanup_cancellation_preserves_exact_public_unknown_outcome() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
                let fixture = Fixture::start(provider, true).await; let dir = tempfile::tempdir().unwrap();
                let service = isolated_accounts(&fixture, dir.path(), Arc::new(FileStore::new(dir.path().join("secrets.json"))));
                let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::Fleet, None).unwrap();
                let acquired = fixture.acquire(&service, &target).await;
                let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                let sync = ControlledRefreshSync::attach(&service, false, true);
                let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                fixture.receipt_mode.store(1, Ordering::SeqCst);
                let initiating_cancel = CancellationToken::new();
                let request = client.request(ApiRequest::get("after-renewal"), &initiating_cancel);
                tokio::pin!(request);
                tokio::select! {
                    result = &mut request => panic!("request completed before the held refresh receipt: {result:?}"),
                    _ = fixture.entered.notified() => {},
                }
                let owner = service.refresh_flight(&client).unwrap();
                let cancel = CancellationToken::new();
                let cancelled = client.request(ApiRequest::get("after-renewal"), &cancel);
                tokio::pin!(cancelled);
                assert!(futures::poll!(&mut cancelled).is_pending());
                cancel.cancel();
                assert!(matches!(cancelled.await, Err(ForgeError::Cancelled(_))));
                fixture.release.notify_one(); sync.rejection_entered.notified().await;
                // Demotion has already cancelled the old account lease, but the
                // detached owner has not yet notified any refresh waiter.
                assert!(client.account_cancel.is_cancelled());
                assert!(futures::poll!(&mut request).is_pending(), "internal cleanup must not substitute Auth for the owner's result");
                let rejected = service.sync_account(&account.id).unwrap().unwrap();
                assert_eq!(rejected.state, ForgeAccountState::NeedsSignIn);
                assert_eq!(rejected.authorization_generation, account.authorization_generation + 1);
                assert!(service.read_secret(&account.id).await.unwrap().1.refresh_pending);
                sync.rejection_release.notify_one();
                let public_error = request.await.unwrap_err();
                let owner_error = service.wait_refresh(owner).await.unwrap_err();
                assert!(matches!(public_error, ForgeError::UnknownOutcome(_)));
                assert_eq!(format!("{public_error:?}"), format!("{owner_error:?}"));
                assert!(service.client_for_origin(&fixture.origin.id, &account.id).await.is_err());
                assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
                assert!(!fixture.seen.lock().iter().any(|(path, _)| path.ends_with("after-renewal")));
                canaries_absent(dir.path());
            }
        }).await.expect("cleanup cancellation and external caller cancellation must have distinct outcomes");
    }

    #[tokio::test]
    async fn native_refresh_late_requests_and_new_leases_join_without_publication() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
                let fixture = Fixture::start(provider, true).await; let dir = tempfile::tempdir().unwrap();
                let service = isolated_accounts(&fixture, dir.path(), Arc::new(FileStore::new(dir.path().join("secrets.json"))));
                let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
                let acquired = fixture.acquire(&service, &target).await;
                let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                let repository = ForgeRepositoryRef { origin: fixture.origin.id.clone(), id: if provider == ForgeKind::Github {
                    StableRepositoryId::Github { repository_id: "17".into(), node_id: "R_17".into() }
                } else { StableRepositoryId::Gitlab { project_id: "17".into() } } };
                service.bind_repository(&repository, &account.id).unwrap();
                let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                let context = ForgeCacheContext { repository: repository.clone(), account: account.id.clone(), authorization_generation: account.authorization_generation,
                    binding_generation: None, origin_revision: fixture.origin.revision, ca_policy: fixture.origin.ca_policy.clone() };
                let initiating = client.clone();
                let first = tokio::spawn(async move { initiating.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await });
                fixture.entered.notified().await;
                let cancel = CancellationToken::new();
                let late = client.request(ApiRequest::get("after-renewal"), &cancel);
                let origin = service.client_for_origin(&fixture.origin.id, &account.id);
                let repository_lease = service.client_for_repository(&repository);
                tokio::pin!(late, origin, repository_lease);
                assert!(futures::poll!(&mut late).is_pending());
                assert!(futures::poll!(&mut origin).is_pending());
                assert!(futures::poll!(&mut repository_lease).is_pending());
                let abandoned_cancel = CancellationToken::new();
                let abandoned = service.client_for_repository_with_priority(&repository, noli_forge::transport::Priority::Interactive, &abandoned_cancel);
                tokio::pin!(abandoned);
                assert!(futures::poll!(&mut abandoned).is_pending());
                abandoned_cancel.cancel();
                assert!(matches!(abandoned.await, Err(ForgeError::Cancelled(_))));
                assert!(client.ensure_current().await.is_err());
                assert!(client.native_account_evidence(&context).is_err());
                let gate = service.lifecycle_gate(&account.id);
                // One poll may stop at a Core read. Wait for all four real
                // flight joins before checking that none owns the lifecycle gate.
                let mut joined = service.refresh_waiters.subscribe();
                tokio::select! {
                    result = joined.wait_for(|count| *count == 4) => { result.unwrap(); },
                    _ = &mut late => panic!("the late request must wait for the held refresh"),
                    _ = &mut origin => panic!("origin acquisition must wait for the held refresh"),
                    _ = &mut repository_lease => panic!("repository acquisition must wait for the held refresh"),
                }
                assert!(gate.try_lock().is_ok(), "joined requests and acquisitions must release the lifecycle gate");
                assert!(service.read_secret(&account.id).await.unwrap().1.refresh_pending);
                assert_eq!(fixture.authorized_reads.load(Ordering::SeqCst), 0);
                fixture.release.notify_one();
                let (first, late, origin, repository_lease) = tokio::join!(first, late, origin, repository_lease);
                for response in [first.unwrap().unwrap(), late.unwrap()] {
                    assert_eq!(response.json::<serde_json::Value>().unwrap()["authorized"], true);
                }
                for acquired in [origin.unwrap(), repository_lease.unwrap()] {
                    assert_eq!(acquired.authorization_generation(), account.authorization_generation);
                    assert_eq!(acquired.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await.unwrap().json::<serde_json::Value>().unwrap()["authorized"], true);
                }
                client.ensure_current().await.unwrap();
                assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
                assert_eq!(fixture.authorized_reads.load(Ordering::SeqCst), 4);
                assert!(!service.read_secret(&account.id).await.unwrap().1.refresh_pending);
                canaries_absent(dir.path());
            }
        }).await.expect("late consumers must share one live automatic refresh");
    }

    #[tokio::test]
    async fn native_refresh_failed_durable_invalidation_retains_pending_fence() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            let fixture = Fixture::start(ForgeKind::Gitlab, true).await; let dir = tempfile::tempdir().unwrap();
            let service = isolated_accounts(&fixture, dir.path(), Arc::new(FileStore::new(dir.path().join("secrets.json"))));
            let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
            let acquired = fixture.acquire(&service, &target).await;
            let installed = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
            let mut account = installed.clone(); account.authorization_generation = i64::MAX as u64;
            assert!(service.core.compare_exchange_forge_account(Some(&installed), &account).unwrap());
            service.account_changed(&account.id);
            let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
            fixture.receipt_mode.store(1, Ordering::SeqCst); fixture.release.notify_one();
            assert!(matches!(client.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await, Err(ForgeError::UnknownOutcome(_))));
            assert_eq!(service.sync_account(&account.id).unwrap(), Some(account.clone()), "generation exhaustion prevents durable demotion");
            assert!(service.read_secret(&account.id).await.unwrap().1.refresh_pending);
            assert!(service.refresh_flight(&client).is_some());
            assert!(client.ensure_current().await.is_err());
            assert!(service.client_for_origin(&fixture.origin.id, &account.id).await.is_err());
            assert!(client.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await.is_err());
            assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
            assert_eq!(fixture.authorized_reads.load(Ordering::SeqCst), 0);
            canaries_absent(dir.path());
        }).await.expect("failed durable cleanup must retain its no-replay fence");
    }

    #[tokio::test]
    async fn native_refresh_obsolete_completion_cannot_remove_replacement_flight() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
                let fixture = Fixture::start(provider, true).await; let dir = tempfile::tempdir().unwrap();
                let service = isolated_accounts(&fixture, dir.path(), Arc::new(FileStore::new(dir.path().join("secrets.json"))));
                let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
                let acquired = fixture.acquire(&service, &target).await;
                let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                let entered = Arc::new(tokio::sync::Notify::new()); let (release, receiver) = std::sync::mpsc::channel();
                service.state.lock().receipt_commit_pause = Some(ReceiptCommitPause { after_commit: true, entered: entered.clone(), release: receiver });
                let old = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                let initiating = old.clone();
                let request = tokio::spawn(async move { initiating.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await });
                fixture.entered.notified().await; fixture.release.notify_one(); entered.notified().await;
                let target = service.prepare_acquired(&fixture.origin.id, account.scope, Some(&account.id)).unwrap();
                let acquired = fixture.acquire(&service, &target).await;
                let replacement = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                let fresh = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                let initiating = fresh.clone();
                let replacement_request = tokio::spawn(async move { initiating.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await });
                fixture.entered.notified().await;
                let replacement_flight = service.refresh_flight(&fresh).unwrap();
                release.send(()).unwrap();
                assert!(request.await.unwrap().is_err(), "old authority cannot dispatch after its committed receipt is superseded");
                assert!(service.refresh_flight(&fresh).unwrap().same_channel(&replacement_flight));
                assert!(fresh.ensure_current().await.is_err());
                let joining = service.client_for_origin(&fixture.origin.id, &account.id);
                tokio::pin!(joining);
                assert!(futures::poll!(&mut joining).is_pending());
                // Do not leave acquisition suspended with the lifecycle guard
                // at a Core await while awaiting the renewal that needs it.
                let mut joined = service.refresh_waiters.subscribe();
                tokio::select! {
                    result = joined.wait_for(|count| *count == 2) => { result.unwrap(); },
                    _ = &mut joining => panic!("acquisition must join the held replacement flight"),
                }
                fixture.release.notify_one();
                assert_eq!(replacement_request.await.unwrap().unwrap().json::<serde_json::Value>().unwrap()["authorized"], true);
                assert_eq!(joining.await.unwrap().authorization_generation(), replacement.authorization_generation);
                assert_eq!(fixture.rotations.load(Ordering::SeqCst), 2);
                assert_eq!(fixture.authorized_reads.load(Ordering::SeqCst), 1);
                canaries_absent(dir.path());
            }
        }).await.expect("an obsolete owner must leave its replacement's live flight intact");
    }

    #[tokio::test]
    async fn acquired_runtime_atomic_install_single_flight_and_ambiguous_restart() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
                let fixture = Fixture::start(provider, true).await; let dir = tempfile::tempdir().unwrap();
                let store = Arc::new(PausedSecretStore::new(dir.path().join("secrets.json"))); let runtime = make_runtime(dir.path(), store.clone());
                runtime.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&fixture.origin).unwrap();
                let service = runtime.forge_accounts(); let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
                let mut acquired = fixture.acquire(&service, &target).await; acquired.installations = vec!["9999".into()];
                let method = acquired.method; let expected_grant = if provider == ForgeKind::Github { ForgeGrant::GithubDevice } else { ForgeGrant::GitlabPkce };
                let (entered, release) = PausedSecretStore::pause(&store.cas); let owner = service.clone();
                let install = tokio::spawn(async move { owner.connect_acquired(target, acquired, &CancellationToken::new()).await });
                tokio::time::timeout(STEP_GUARD, entered.notified()).await.unwrap();
                assert!(runtime.core().forge_accounts().unwrap().is_empty(), "the account must not publish before the complete secret CAS");
                let vault = Zeroizing::new(std::fs::read_to_string(dir.path().join("secrets.json")).unwrap());
                let entries: BTreeMap<String, Zeroizing<String>> = serde_json::from_str(&vault).unwrap();
                let installed = entries.iter().find(|(key, _)| key.starts_with("forge.account.")).map(|(_, value)| ForgeSecret::decode(value).unwrap()).unwrap();
                assert_eq!(installed.grant, Some(expected_grant)); assert!(installed.refresh.is_some()); assert!(installed.expires_ms.is_some());
                release.send(()).unwrap(); let account = install.await.unwrap().unwrap();
                assert_eq!(account.method, method); assert_eq!(account.installations, if provider == ForgeKind::Github { vec!["41".to_owned()] } else { vec![] });
                let (_, initial) = service.read_secret(&account.id).await.unwrap(); assert_eq!(initial.grant, Some(expected_grant)); assert!(initial.refresh.as_deref().is_some_and(|value| value == REFRESH));
                assert_eq!(initial.refresh_expires_ms.is_some(), provider == ForgeKind::Github);
                let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                let mut callers = tokio::task::JoinSet::new(); let mut first = None;
                for index in 0..20 { let client = client.clone(); let handle = callers.spawn(async move { client.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await }); if index == 0 { first = Some(handle); } }
                tokio::time::timeout(STEP_GUARD, fixture.entered.notified()).await.unwrap(); first.unwrap().abort(); fixture.release.notify_one();
                let mut abandoned = 0;
                while let Some(result) = callers.join_next().await { match result { Ok(result) => { assert_eq!(result.unwrap().json::<serde_json::Value>().unwrap()["authorized"], true); }, Err(error) if error.is_cancelled() => abandoned += 1, Err(error) => panic!("native caller failed: {error}") } }
                assert_eq!(abandoned, 1); assert_eq!(client.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await.unwrap().json::<serde_json::Value>().unwrap()["authorized"], true);
                assert_eq!(fixture.authorized_reads.load(Ordering::SeqCst), 20);
                let old = service.transport.client(fixture.origin.clone(), Some(CaTrust::from_pem(fixture.pem.as_bytes()).unwrap()), ActorContext::Account { id: account.id.clone(), credential: BearerCredential::new(ACCESS).unwrap() }).unwrap();
                assert!(matches!(old.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await, Err(ForgeError::Auth(_))), "the real provider endpoint must reject the old bearer");
                assert_eq!(fixture.authorized_reads.load(Ordering::SeqCst), 20);
                assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1); assert_eq!(client.authorization_generation(), account.authorization_generation);
                let (_, mut secret) = service.read_secret(&account.id).await.unwrap(); assert_eq!(secret.revision, 2); assert_eq!(secret.grant, Some(expected_grant)); assert!(&*secret.access == ROTATED);
                assert_eq!(service.sync_account(&account.id).unwrap(), Some(account.clone()), "renewal must retain the acting identity and verified installations");
                secret.expires_ms = Some(1); store.set(&secret_key(&account.id), &secret.encode().unwrap()).unwrap(); fixture.receipt_mode.store(1, Ordering::SeqCst); fixture.release.notify_one();
                assert!(matches!(client.request(ApiRequest::get("ambiguous"), &CancellationToken::new()).await, Err(ForgeError::UnknownOutcome(_))));
                assert!(service.read_secret(&account.id).await.unwrap().1.refresh_pending);
                runtime.shutdown().await; drop(client); drop(service); drop(runtime);
                let restarted = make_runtime(dir.path(), store.clone()); let service = restarted.forge_accounts();
                assert!(service.client_for_origin(&fixture.origin.id, &account.id).await.is_err());
                let rejected = service.sync_account(&account.id).unwrap().unwrap();
                assert_eq!(rejected.state, ForgeAccountState::NeedsSignIn);
                assert_eq!(rejected.authorization_generation, account.authorization_generation + 1);
                assert!(service.read_secret(&account.id).await.unwrap().1.refresh_pending);
                assert_eq!(fixture.rotations.load(Ordering::SeqCst), 2);
                service.logout(&account.id).await.unwrap(); assert!(store.get(&secret_key(&account.id)).unwrap().is_none());
                restarted.shutdown().await; canaries_absent(dir.path());
            }
        }).await.expect("native acquisition/rotation campaign must settle");
    }

    #[tokio::test]
    async fn acquired_runtime_reconnect_authority_installation_and_historical_provenance() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            let fixture = Fixture::start(ForgeKind::Github, false).await; let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(FileStore::new(dir.path().join("secrets.json"))); let runtime = make_runtime(dir.path(), store.clone());
            runtime.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&fixture.origin).unwrap(); let service = runtime.forge_accounts();
            let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap(); let acquired = fixture.acquire(&service, &target).await;
            let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
            let repository = ForgeRepositoryRef { origin: fixture.origin.id.clone(), id: StableRepositoryId::Github { repository_id: "17".into(), node_id: "R_17".into() } };
            service.bind_repository(&repository, &account.id).unwrap(); assert!(service.client_for_repository(&repository).await.is_ok());
            fixture.membership.store(false, Ordering::SeqCst); assert!(matches!(service.client_for_repository(&repository).await, Err(ForgeError::PermissionDenied(_))));
            let target = service.prepare_acquired(&fixture.origin.id, account.scope, Some(&account.id)).unwrap(); let acquired = fixture.acquire(&service, &target).await;
            fixture.user.store(8, Ordering::SeqCst); assert!(service.connect_acquired(target, acquired, &CancellationToken::new()).await.is_err()); fixture.user.store(7, Ordering::SeqCst);
            assert_eq!(service.sync_account(&account.id).unwrap().unwrap().authorization_generation, account.authorization_generation);
            let target = service.prepare_acquired(&fixture.origin.id, account.scope, Some(&account.id)).unwrap(); let acquired = fixture.acquire(&service, &target).await;
            let reconnected = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
            assert_eq!(reconnected.id, account.id); assert_eq!(reconnected.authorization_generation, account.authorization_generation + 1);
            let account = reconnected;
            let mut configuration = fixture.origin.clone();
            for change in ["bundle_trust", "origin", "trust", "cancel", "activation"] {
                let target = service.prepare_acquired(&fixture.origin.id, account.scope, Some(&account.id)).unwrap(); let mut acquired = fixture.acquire(&service, &target).await; let cancel = CancellationToken::new();
                if change == "cancel" { cancel.cancel(); }
                else if change == "bundle_trust" { acquired.trust = None; }
                else if change == "activation" { let mut newer = account.clone(); newer.authorization_generation += 1; runtime.core().compare_exchange_forge_account(Some(&account), &newer).unwrap(); }
                else { let mut changed = configuration.clone(); changed.revision += 1; if change == "trust" { changed.ca_policy = None; } runtime.configure_forge_origin(&changed).unwrap(); }
                assert!(service.connect_acquired(target, acquired, &cancel).await.is_err());
                if change == "origin" || change == "trust" { configuration.revision += 2; runtime.configure_forge_origin(&configuration).unwrap(); }
            }
            let (_, mut historical) = service.read_secret(&account.id).await.unwrap(); historical.grant = None; historical.expires_ms = Some(1); store.set(&secret_key(&account.id), &historical.encode().unwrap()).unwrap();
            let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap(); assert!(client.request(ApiRequest::get("must-not-renew-unknown"), &CancellationToken::new()).await.is_err()); assert_eq!(fixture.rotations.load(Ordering::SeqCst), 0);
            assert_eq!(service.sync_account(&account.id).unwrap().unwrap().state, ForgeAccountState::NeedsSignIn);
            let target = service.prepare_acquired(&fixture.origin.id, account.scope, Some(&account.id)).unwrap();
            let acquired = fixture.acquire(&service, &target).await;
            let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
            let (_, mut expired) = service.read_secret(&account.id).await.unwrap(); expired.expires_ms = Some(1); expired.refresh_expires_ms = Some(1);
            store.set(&secret_key(&account.id), &expired.encode().unwrap()).unwrap();
            let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
            assert!(client.request(ApiRequest::get("must-not-renew-expired"), &CancellationToken::new()).await.is_err()); assert_eq!(fixture.rotations.load(Ordering::SeqCst), 0);
            assert_eq!(service.sync_account(&account.id).unwrap().unwrap().state, ForgeAccountState::NeedsSignIn);
            runtime.shutdown().await; canaries_absent(dir.path());
        }).await.expect("native acquisition authority campaign must settle");
    }
    #[tokio::test]
    async fn acquired_runtime_revoke_during_dispatched_rotation_cannot_restore_secret() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
                let fixture = Fixture::start(provider, true).await; let dir = tempfile::tempdir().unwrap();
                let store = Arc::new(FileStore::new(dir.path().join("secrets.json"))); let runtime = make_runtime(dir.path(), store.clone());
                runtime.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&fixture.origin).unwrap();
                let service = runtime.forge_accounts(); let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
                let acquired = fixture.acquire(&service, &target).await; let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap(); let owner = service.clone();
                let renewal = tokio::spawn(async move { owner.renew(&client).await });
                tokio::time::timeout(Duration::from_secs(5), fixture.entered.notified()).await.unwrap();
                service.logout(&account.id).await.unwrap(); fixture.release.notify_one();
                assert!(matches!(renewal.await.unwrap(), Err(ForgeError::UnknownOutcome(_))));
                assert!(store.get(&secret_key(&account.id)).unwrap().is_none());
                assert_eq!(service.sync_account(&account.id).unwrap().unwrap().state, ForgeAccountState::Revoked);
                assert!(service.client_for_origin(&fixture.origin.id, &account.id).await.is_err()); assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
                runtime.shutdown().await; canaries_absent(dir.path());
            }
        }).await.expect("revoked native renewal must settle without resurrecting credentials");
    }
    #[tokio::test]
    async fn acquired_runtime_incomplete_receipts_keep_pending_without_replay() {
        for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
            for mode in 1..=6 {
                tokio::time::timeout(CASE_SETTLES, async {
                    let fixture = Fixture::start(provider, true).await; let dir = tempfile::tempdir().unwrap();
                    let store = Arc::new(FileStore::new(dir.path().join("secrets.json"))); let runtime = make_runtime(dir.path(), store.clone());
                    runtime.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&fixture.origin).unwrap();
                    let service = runtime.forge_accounts(); let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
                    let acquired = fixture.acquire(&service, &target).await; let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                    fixture.receipt_mode.store(mode, Ordering::SeqCst); fixture.release.notify_one();
                    let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                    assert!(matches!(client.request(ApiRequest::get("incomplete-renewal"), &CancellationToken::new()).await, Err(ForgeError::UnknownOutcome(_))), "ambiguous renewal receipt mode {mode} must remain unknown");
                    let (_, secret) = service.read_secret(&account.id).await.unwrap(); assert!(secret.refresh_pending); assert_eq!(secret.revision, 1);
                    assert!(client.request(ApiRequest::get("must-not-replay"), &CancellationToken::new()).await.is_err()); assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
                    let mut rejected = account.clone(); rejected.state = ForgeAccountState::NeedsSignIn;
                    rejected.authorization_generation += 1;
                    assert_eq!(service.sync_account(&account.id).unwrap(), Some(rejected));
                    assert!(service.client_for_origin(&fixture.origin.id, &account.id).await.is_err());
                    runtime.shutdown().await; canaries_absent(dir.path());
                }).await.expect("ambiguous native renewal receipts must fail without a retry loop");
            }
        }
    }
    #[tokio::test]
    async fn acquired_runtime_final_receipt_commit_is_authority_guarded() {
        for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
            for after_commit in [false, true] {
                for change in ["origin", "trust", "activation"] {
                    tokio::time::timeout(CASE_SETTLES, async {
                        let fixture = Fixture::start(provider, true).await; let dir = tempfile::tempdir().unwrap();
                        let store = Arc::new(FileStore::new(dir.path().join("secrets.json"))); let runtime = make_runtime(dir.path(), store.clone());
                        runtime.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&fixture.origin).unwrap();
                        let service = runtime.forge_accounts(); let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
                        let acquired = fixture.acquire(&service, &target).await; let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                        let entered = Arc::new(tokio::sync::Notify::new()); let (release, receiver) = std::sync::mpsc::channel();
                        service.state.lock().receipt_commit_pause = Some(ReceiptCommitPause { after_commit, entered: entered.clone(), release: receiver });
                        let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                        fixture.release.notify_one(); let owner = service.clone(); let renewing = client.clone();
                        let renewal = tokio::spawn(async move { owner.renew(&renewing).await });
                        tokio::time::timeout(Duration::from_secs(5), entered.notified()).await.unwrap();
                        // Neither barrier holds Core or SecretStore locks. The
                        // provider has returned; only final CAS/delivery waits.
                        let (before, secret) = service.read_secret(&account.id).await.unwrap();
                        assert_eq!(secret.refresh_pending, !after_commit); assert_eq!(secret.revision, if after_commit { 2 } else { 1 });
                        assert!(&*secret.access == if after_commit { ROTATED } else { ACCESS });
                        let expected = if change == "activation" {
                            let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, Some(&account.id)).unwrap();
                            let acquired = fixture.acquire(&service, &target).await;
                            let replacement = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                            assert_eq!(replacement.authorization_generation, account.authorization_generation + 1);
                            let (encoded, secret) = service.read_secret(&account.id).await.unwrap();
                            assert!(!secret.refresh_pending); assert!(&*secret.access == ACCESS);
                            assert_eq!(secret.revision, if after_commit { 3 } else { 2 });
                            encoded
                        } else {
                            let mut origin = fixture.origin.clone(); origin.revision += 1;
                            if change == "trust" { origin.ca_policy = None; }
                            runtime.configure_forge_origin(&origin).unwrap();
                            before
                        };
                        release.send(()).unwrap();
                        let result = renewal.await.unwrap();
                        if after_commit { assert!(result.is_ok(), "a committed receipt remains the owner's successful result"); }
                        else { assert!(matches!(result, Err(ForgeError::UnknownOutcome(_))), "stale authority must not install a consumed grant receipt"); }
                        let (actual, _) = service.read_secret(&account.id).await.unwrap(); assert!(*actual == *expected, "receipt delivery must not overwrite pending or a newer activation");
                        assert!(client.ensure_current().await.is_err()); assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
                        runtime.shutdown().await; canaries_absent(dir.path());
                    }).await.expect("queued final receipt CAS and committed receipt delivery must settle");
                }
            }
        }
    }
    #[tokio::test]
    async fn acquired_runtime_abandoned_rejection_fences_only_its_pending_grant() {
        for provider in [ForgeKind::Github, ForgeKind::Gitlab] {
            for replacement in ["none", "revision", "pending_revision", "activation"] {
                tokio::time::timeout(CASE_SETTLES, async {
                    let fixture = Fixture::start(provider, true).await; let dir = tempfile::tempdir().unwrap();
                    let store = Arc::new(FileStore::new(dir.path().join("secrets.json"))); let runtime = make_runtime(dir.path(), store.clone());
                    runtime.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&fixture.origin).unwrap();
                    let service = runtime.forge_accounts(); let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
                    let acquired = fixture.acquire(&service, &target).await; let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                    fixture.receipt_mode.store(7, Ordering::SeqCst);
                    let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                    let mut requests = tokio::task::JoinSet::new();
                    for _ in 0..20 {
                        let caller = client.clone();
                        requests.spawn(async move { caller.request(ApiRequest::get("abandoned-renewal"), &CancellationToken::new()).await });
                    }
                    tokio::time::timeout(Duration::from_secs(5), fixture.entered.notified()).await.unwrap();
                    let mut owner = service.state.lock().refreshing.get(&account.id).unwrap().1.clone();
                    requests.abort_all();
                    let mut abandoned = 0;
                    while let Some(result) = requests.join_next().await { assert!(result.unwrap_err().is_cancelled()); abandoned += 1; }
                    assert_eq!(abandoned, 20);
                    let (pending, mut secret) = service.read_secret(&account.id).await.unwrap(); assert!(secret.refresh_pending);
                    let mut expected_account = account.clone();
                    let expected_secret = if matches!(replacement, "revision" | "pending_revision") {
                        let _guard = service.lifecycle_gate(&account.id).lock_owned().await;
                        secret.revision += 1; secret.refresh_pending = replacement == "pending_revision"; secret.expires_ms = Some(now_ms() + 7_200_000);
                        secret.access = Zeroizing::new(ROTATED.into());
                        let encoded = secret.encode().unwrap();
                        assert!(service.cas_secret(&account.id, Some(pending), Some(encoded.clone())).await.unwrap());
                        encoded
                    } else if replacement == "activation" {
                        let target = service.prepare_acquired(&fixture.origin.id, account.scope, Some(&account.id)).unwrap();
                        let acquired = fixture.acquire(&service, &target).await;
                        expected_account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                        service.read_secret(&account.id).await.unwrap().0
                    } else {
                        expected_account.state = ForgeAccountState::NeedsSignIn; expected_account.authorization_generation += 1;
                        pending
                    };
                    fixture.release.notify_one();
                    let result = loop {
                        if let Some(result) = owner.borrow().clone() { break result; }
                        owner.changed().await.unwrap();
                    };
                    if replacement != "activation" { assert!(matches!(result, Err(ForgeError::Auth(_)))); }
                    else { assert!(result.is_err()); }
                    assert_eq!(service.sync_account(&account.id).unwrap(), Some(expected_account));
                    assert!(*service.read_secret(&account.id).await.unwrap().0 == *expected_secret);
                    if matches!(replacement, "none" | "pending_revision") {
                        assert!(client.ensure_current().await.is_err());
                        assert!(service.client_for_origin(&fixture.origin.id, &account.id).await.is_err());
                        assert!(client.request(ApiRequest::get("must-not-replay"), &CancellationToken::new()).await.is_err());
                    } else if replacement == "revision" {
                        client.ensure_current().await.unwrap();
                        let fresh = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                        assert_eq!(fresh.request(ApiRequest::get("after-renewal"), &CancellationToken::new()).await.unwrap().json::<serde_json::Value>().unwrap()["authorized"], true);
                    }
                    assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
                    assert_eq!(fixture.authorized_reads.load(Ordering::SeqCst), usize::from(replacement == "revision"));
                    runtime.shutdown().await; canaries_absent(dir.path());
                }).await.expect("detached rejected rotation must settle even with no remaining API callers");
            }
        }
    }
    #[tokio::test]
    async fn acquired_runtime_gitlab_error_status_receipts_remain_private_and_nonreplayable() {
        for status in [400, 401, 403] {
            for mode in [1, 2, 3, 4, 7, 8] {
                tokio::time::timeout(CASE_SETTLES, async {
                    let fixture = Fixture::start(ForgeKind::Gitlab, true).await; let dir = tempfile::tempdir().unwrap();
                    let store = Arc::new(FileStore::new(dir.path().join("secrets.json"))); let runtime = make_runtime(dir.path(), store.clone());
                    runtime.register_forge_ca_policy(fixture.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&fixture.origin).unwrap();
                    let service = runtime.forge_accounts(); let target = service.prepare_acquired(&fixture.origin.id, ForgeCredentialScope::ThisMachine, None).unwrap();
                    let acquired = fixture.acquire(&service, &target).await; let account = service.connect_acquired(target, acquired, &CancellationToken::new()).await.unwrap();
                    fixture.receipt_mode.store(mode, Ordering::SeqCst); fixture.receipt_status.store(status, Ordering::SeqCst); fixture.release.notify_one();
                    let client = service.client_for_origin(&fixture.origin.id, &account.id).await.unwrap();
                    let error = client.request(ApiRequest::get("consumed-error-receipt"), &CancellationToken::new()).await.unwrap_err();
                    if mode >= 7 { assert!(matches!(error, ForgeError::Auth(_)), "pure terminal OAuth errors retain their definitive classification"); }
                    else { assert!(matches!(error, ForgeError::UnknownOutcome(_)), "HTTP {status} must not hide a mixed or malformed receipt (mode {mode})"); }
                    let rendered = format!("{error:?} {error}");
                    for token in [ACCESS, REFRESH, ROTATED, NEXT] { assert!(!rendered.contains(token), "private receipt escaped through an error"); }
                    let (pending, secret) = service.read_secret(&account.id).await.unwrap(); assert!(secret.refresh_pending); assert_eq!(secret.revision, 1);
                    assert!(client.request(ApiRequest::get("must-not-replay"), &CancellationToken::new()).await.is_err()); assert_eq!(fixture.rotations.load(Ordering::SeqCst), 1);
                    assert!(*service.read_secret(&account.id).await.unwrap().0 == *pending);
                    let mut expected = account.clone(); expected.state = ForgeAccountState::NeedsSignIn;
                    expected.authorization_generation += 1;
                    assert_eq!(service.sync_account(&expected.id).unwrap(), Some(expected));
                    runtime.shutdown().await; canaries_absent(dir.path());
                }).await.expect("consumed grant error receipts must not be retried or exposed");
            }
        }
    }

    /// A GitHub deployment that hides `owner/hidden` (404) and paginates installations
    /// and repository listings with Link headers. Installation 42's listing can be held.
    struct InstallationServer { origin: ForgeOrigin, pem: String, installed: Arc<AtomicBool>, gated: Arc<AtomicBool>, entered: Arc<tokio::sync::Notify>, release: Arc<tokio::sync::Semaphore>, seen: Arc<Mutex<Vec<(String, usize)>>>, stop: CancellationToken }
    impl Drop for InstallationServer { fn drop(&mut self) { self.stop.cancel(); } }
    impl InstallationServer {
        async fn start() -> Self {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
            let pem = certificate.cert.pem();
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
            let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![certificate.cert.der().clone()], key.into()).unwrap();
            let acceptor = TlsAcceptor::from(Arc::new(config));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("https://{}", listener.local_addr().unwrap());
            let origin = ForgeOrigin { artifact_registry_base: None, id: ForgeOriginId(base.clone()), provider: ForgeKind::Github, web_base: base.clone(), rest_base: format!("{base}/api/v3"), graphql_base: None, ca_policy: Some(CaTrust::from_pem(pem.as_bytes()).unwrap().policy_ref()), revision: 1 };
            let server = Self { origin, pem, installed: Arc::new(AtomicBool::new(true)), gated: Arc::new(AtomicBool::new(false)), entered: Arc::new(tokio::sync::Notify::new()),
                release: Arc::new(tokio::sync::Semaphore::new(0)), seen: Arc::new(Mutex::new(Vec::new())), stop: CancellationToken::new() };
            let (installed, gated, entered, release, seen, stop) = (server.installed.clone(), server.gated.clone(), server.entered.clone(), server.release.clone(), server.seen.clone(), server.stop.clone());
            tokio::spawn(async move {
                loop {
                    let accepted = tokio::select! { _ = stop.cancelled() => break, result = listener.accept() => result };
                    let Ok((stream, _)) = accepted else { break; };
                    let (acceptor, base, installed, gated, entered, release, seen, stop) = (acceptor.clone(), base.clone(), installed.clone(), gated.clone(), entered.clone(), release.clone(), seen.clone(), stop.clone());
                    tokio::spawn(async move {
                        let Ok(mut stream) = acceptor.accept(stream).await else { return; };
                        let mut bytes = Vec::new(); let mut buffer = [0; 4096];
                        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                            let count = stream.read(&mut buffer).await.unwrap_or(0);
                            if count == 0 || bytes.len() > 64 * 1024 { return; }
                            bytes.extend_from_slice(&buffer[..count]);
                        }
                        let header = String::from_utf8_lossy(&bytes).into_owned();
                        let target = header.lines().next().unwrap().split_ascii_whitespace().nth(1).unwrap().to_owned();
                        let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
                        let page: usize = url::form_urlencoded::parse(query.as_bytes()).find(|(key, _)| key == "page").map_or(1, |(_, value)| value.parse().unwrap());
                        seen.lock().push((path.to_owned(), page));
                        let next = |page: usize| Some(format!("<{base}{path}?per_page=100&page={page}>; rel=\"next\""));
                        let installation = |id: u64| serde_json::json!({"id":id,"app_id":167,"app_slug":"fixture-app","client_id":"Iv1.fixture","html_url":format!("{base}/settings/installations/{id}"),
                            "repository_selection":"selected","suspended_at":null,"suspended_by":null,"permissions":{"issues":"write","metadata":"read"}});
                        let visible = serde_json::json!({"id":17,"node_id":"R_17","full_name":"owner/visible","html_url":format!("{base}/owner/visible"),"default_branch":"main","permissions":{"push":true}});
                        let (status, body, link) = match path {
                            "/api/v3/repos/owner/visible" | "/api/v3/repositories/17" => (200, visible, None),
                            "/api/v3/user/installations" if !installed.load(Ordering::SeqCst) => (200, serde_json::json!({"total_count":0,"installations":[]}), None),
                            "/api/v3/user/installations" if page == 1 => (200, serde_json::json!({"total_count":2,"installations":[installation(41)]}), next(2)),
                            "/api/v3/user/installations" => (200, serde_json::json!({"total_count":2,"installations":[installation(42)]}), None),
                            "/api/v3/user/installations/41/repositories" if page == 1 => (200, serde_json::json!({"total_count":2,"repositories":[{"id":1,"node_id":"R_1","full_name":"owner/a"}]}), next(2)),
                            "/api/v3/user/installations/41/repositories" => (200, serde_json::json!({"total_count":2,"repositories":[{"id":2,"node_id":"R_2","full_name":"owner/b"}]}), None),
                            "/api/v3/user/installations/42/repositories" => {
                                if gated.load(Ordering::SeqCst) {
                                    entered.notify_one();
                                    tokio::select! { _ = stop.cancelled() => return, permit = release.acquire() => drop(permit) }
                                }
                                (200, serde_json::json!({"total_count":1,"repositories":[visible]}), None)
                            }
                            _ => (404, serde_json::json!({"message":"Not Found","documentation_url":"https://docs.github.com/rest"}), None),
                        };
                        let body = serde_json::to_vec(&body).unwrap();
                        let link = link.map(|link| format!("Link: {link}\r\n")).unwrap_or_default();
                        let reason = if status == 200 { "OK" } else { "Not Found" };
                        let header = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{link}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        let _ = stream.write_all(header.as_bytes()).await; let _ = stream.write_all(&body).await; let _ = stream.shutdown().await;
                    });
                }
            });
            server
        }
        /// Installation discovery requests (first pages) since `from`.
        fn discoveries(&self, from: usize) -> usize { self.seen.lock()[from..].iter().filter(|(path, page)| path == "/api/v3/user/installations" && *page == 1).count() }
    }

    #[tokio::test]
    async fn github_app_access_failures_explain_installation_through_lookup_and_admission() {
        tokio::time::timeout(CAMPAIGN_GUARD, async {
            let server = InstallationServer::start().await; let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(FileStore::new(dir.path().join("secrets.json"))); let runtime = make_runtime(dir.path(), store.clone());
            runtime.register_forge_ca_policy(server.pem.as_bytes()).unwrap(); runtime.configure_forge_origin(&server.origin).unwrap();
            let service = runtime.forge_accounts(); let origin = server.origin.id.clone();
            let add = |method: ForgeAuthMethod, installations: &[&str], user: &str| {
                let mut account = account(&server.origin); account.method = method; account.user_id = user.into();
                account.installations = installations.iter().map(|id| (*id).to_owned()).collect();
                assert!(runtime.core().compare_exchange_forge_account(None, &account).unwrap());
                store.set(&secret_key(&account.id), &ForgeSecret::scoped(Zeroizing::new(format!("installation-canary-{user}"))).encode().unwrap()).unwrap();
                account
            };
            let app = add(ForgeAuthMethod::GithubApp, &["41"], "17");
            let token = add(ForgeAuthMethod::ScopedToken, &[], "18");
            let failure = |error: crate::runtime::Failure| error.to_ui("installation-test");

            // Lookup success and non-App 404s never probe installations.
            let from = server.seen.lock().len();
            crate::sources::lookup(&runtime, &origin, &app.id, "owner/visible").await.unwrap();
            let genuine = failure(crate::sources::lookup(&runtime, &origin, &token.id, "owner/hidden").await.unwrap_err());
            assert_eq!(genuine.code, "forge_not_found");
            assert_eq!(server.discoveries(from), 0);

            // A hidden repository the paginated installations do not grant.
            let from = server.seen.lock().len();
            let denied = failure(crate::sources::lookup(&runtime, &origin, &app.id, "owner/hidden").await.unwrap_err());
            assert_eq!(denied.code, "forge_permission_denied", "{}", denied.message);
            let base = &server.origin.web_base;
            assert!(denied.message.starts_with("The fixture-app GitHub App is installed, but none of its installations grants access to owner/hidden."), "{}", denied.message);
            assert!(denied.message.ends_with(&format!(" {base}/settings/installations/41 {base}/settings/installations/42 {base}/apps/fixture-app/installations/new")), "{}", denied.message);
            let requested: Vec<_> = server.seen.lock()[from..].to_vec();
            for (path, page) in [("/api/v3/user/installations", 2), ("/api/v3/user/installations/41/repositories", 2), ("/api/v3/user/installations/42/repositories", 1)] {
                assert!(requested.contains(&(path.to_owned(), page)), "{path} page {page} in {requested:?}");
            }

            // No installation at all: the custom App's slug is unknown, so no guessed link.
            server.installed.store(false, Ordering::SeqCst);
            let missing = failure(crate::sources::lookup(&runtime, &origin, &app.id, "owner/hidden").await.unwrap_err());
            assert_eq!(missing.code, "forge_permission_denied");
            assert!(missing.message.starts_with("The GitHub App you signed in with isn't installed on any GitHub account"), "{}", missing.message);
            assert!(!missing.message.contains("https://"), "{}", missing.message);
            server.installed.store(true, Ordering::SeqCst);

            // Admission: the repository is in installation 42, added after sign-in.
            let repository = ForgeRepositoryRef { origin: origin.clone(), id: StableRepositoryId::Github { repository_id: "17".into(), node_id: "R_17".into() } };
            let stale = service.client_for_origin(&origin, &app.id).await.unwrap().cache_context(&repository).await.unwrap_err();
            assert_eq!(stale.code(), "forge_permission_denied");
            assert!(stale.to_string().contains("after this account signed in. Reconnect this account"), "{stale}");
            let current = add(ForgeAuthMethod::GithubApp, &["41", "42"], "19");
            let from = server.seen.lock().len();
            service.client_for_origin(&origin, &current.id).await.unwrap().cache_context(&repository).await.unwrap();
            assert_eq!(server.discoveries(from), 1, "admission reads installations once and does not explain success");

            // Held provider I/O: other access proceeds, and cancellation is prompt.
            server.gated.store(true, Ordering::SeqCst);
            let held = { let runtime = runtime.clone(); let origin = origin.clone(); let account = app.id.clone();
                tokio::spawn(async move { crate::sources::lookup(&runtime, &origin, &account, "owner/hidden").await }) };
            tokio::time::timeout(Duration::from_secs(10), server.entered.notified()).await.expect("explanation reaches the held listing");
            tokio::time::timeout(Duration::from_secs(5), crate::sources::lookup(&runtime, &origin, &app.id, "owner/visible")).await.expect("another lookup is not blocked").unwrap();
            assert!(!service.connections().unwrap().is_empty());
            service.account_changed(&app.id);
            let revoked = tokio::time::timeout(Duration::from_secs(5), held).await.expect("authority loss ends the explanation").unwrap().unwrap_err();
            assert_eq!(failure(revoked).code, "forge_not_found", "evidence under lost authority explains nothing");

            let hidden = ForgeRepositoryRef { origin: origin.clone(), id: StableRepositoryId::Github { repository_id: "99".into(), node_id: "R_99".into() } };
            service.bind_repository(&hidden, &app.id).unwrap();
            let cancel = CancellationToken::new();
            let diagnostics = { let service = service.clone(); let cancel = cancel.clone(); let hidden = hidden.clone();
                tokio::spawn(async move { service.diagnostics(&hidden, &cancel).await }) };
            tokio::time::timeout(Duration::from_secs(10), server.entered.notified()).await.expect("diagnostics admission reaches the held listing");
            cancel.cancel();
            let cancelled = tokio::time::timeout(Duration::from_secs(5), diagnostics).await.expect("caller cancellation ends diagnostics").unwrap().unwrap_err();
            assert!(!cancelled.to_string().contains("is installed"), "a cancelled explanation keeps the original error: {cancelled}");
            server.release.add_permits(64);
            runtime.shutdown().await;
        }).await.expect("installation explanations stay bounded");
    }
}
